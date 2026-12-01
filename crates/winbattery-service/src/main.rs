// WinBattery is a Windows service: the SCM, WMI and the named pipe are the
// program, not a portability layer. A non-Windows build is refused here rather
// than failing later at a missing Win32 symbol.
#[cfg(not(windows))]
compile_error!(
    "WinBattery targets Windows only: the service registers with the SCM and reads WMI."
);

mod client;
mod engine;
mod log;
mod pipe;
mod provider;
mod record;
mod service;
mod service_host;
mod settings;
mod wmi;

use provider::HpProvider;
use winbattery_core::charge::ChargeMode;
use winbattery_core::conflict::ConflictResolution;
use winbattery_core::ipc::{Request, Response};
use winbattery_core::policy::BiosPolicy;
use winbattery_core::provider::ChargeControl;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);

    if has("--help") || has("-h") {
        print_help();
        return Ok(());
    }

    if args.is_empty() {
        return service_host::run_dispatcher();
    }

    if has("--console") {
        return service_host::run_console_service();
    }

    if has("--install") {
        return service_host::install();
    }

    if has("--uninstall") {
        return service_host::uninstall();
    }

    if has("--pipe-test") {
        let runtime = tokio::runtime::Runtime::new()?;
        let acl = pipe::create_pipe_acl();
        match runtime.block_on(async { pipe::create_pipe(&acl) }) {
            Ok(_) => println!("pipe created successfully"),
            Err(error) => println!("pipe creation failed: {error:?}"),
        }
        return Ok(());
    }

    if has("--client") {
        let action = value_after(&args, "--client").unwrap_or_else(|| "status".to_string());
        let request = match action.as_str() {
            "status" => Request::GetStatus,
            "diagnostics" => Request::GetDiagnostics,
            "band" => Request::SetBand {
                stop: value_after(&args, "--stop")
                    .and_then(|value| value.parse::<u8>().ok())
                    .unwrap_or(80),
            },
            "policy" => Request::SetPolicy {
                policy: parse_policy(&args),
            },
            "resolve" => Request::ResolveConflict {
                resolution: match value_after(&args, "--resolution").as_deref() {
                    Some("retry") => ConflictResolution::Retry,
                    _ => ConflictResolution::UseBios,
                },
            },
            "restore" => Request::RestoreAuto,
            "export" => Request::ExportDiagnostics,
            other => {
                eprintln!("unknown client request: {other}");
                return Ok(());
            }
        };

        let runtime = tokio::runtime::Runtime::new()?;
        let response: Response = runtime.block_on(client::request(&request))?;
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(());
    }

    if has("--instances") {
        let connection = wmi::WmiConnection::connect(r"root\wmi")?;
        let rows = connection.query("SELECT * FROM hpqBIntM")?;
        for row in rows {
            println!(
                "path={:?} instance={:?} active={:?}",
                row.get_string("__PATH"),
                row.get_string("InstanceName"),
                row.get_bool("Active")
            );
        }
        return Ok(());
    }

    if has("--debug-bios") {
        let connection = wmi::WmiConnection::connect(r"root\HP\InstrumentedBIOS")?;
        let rows = connection
            .query("SELECT Name, IsReadOnly, SecurityLevel, DisplayInUI FROM HP_BIOSEnumeration")?;
        for row in rows {
            let name = row.get_string("Name").unwrap_or_default();
            if name.trim().is_empty() {
                continue;
            }
            println!(
                "{} | ro_vt={:?} ro={:?} | sec_vt={:?} sec={:?} | ui_vt={:?} ui={:?}",
                name,
                row.variant_type("IsReadOnly"),
                row.get_bool("IsReadOnly"),
                row.variant_type("SecurityLevel"),
                row.get_u32("SecurityLevel"),
                row.variant_type("DisplayInUI"),
                row.get_bool("DisplayInUI")
            );
        }
        return Ok(());
    }

    if has("--probe") {
        let mut provider = HpProvider::new()?;
        let capabilities = provider.probe()?;
        let state = provider.read()?;
        let inventory = provider.read_inventory()?;
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "capabilities": capabilities,
                "state": state,
                "inventory": inventory,
            }))?
        );
        return Ok(());
    }

    if has("--restore") {
        let mut provider = HpProvider::new()?;
        provider.write_mode(ChargeMode::Auto)?;
        println!("{}", serde_json::to_string_pretty(&provider.read()?)?);
        return Ok(());
    }
    let stop = value_after(&args, "--stop")
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or(80);
    let policy = parse_policy(&args);
    let apply = has("--apply");

    if has("--run") {
        return service::run_console(stop, policy, apply, false);
    }

    if has("--once") {
        return service::run_console(stop, policy, apply, true);
    }

    if has("--status") {
        let mut worker = service::Worker::new(settings::Settings { stop, policy })?;
        worker.tick(false)?;
        println!("{}", serde_json::to_string_pretty(&worker.status())?);
        return Ok(());
    }

    print_help();
    Ok(())
}

fn value_after(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn parse_policy(args: &[String]) -> BiosPolicy {
    match value_after(args, "--policy").as_deref() {
        Some("always") => BiosPolicy::Always,
        Some("monitor-only") | Some("monitor") => BiosPolicy::MonitorOnly,
        _ => BiosPolicy::Automatic,
    }
}

fn print_help() {
    println!(
        "WinBattery service\n\
         \n\
         Usage:\n\
           winbattery-service                         run as a Windows service (SCM)\n\
           winbattery-service --console               run the service in the foreground\n\
           winbattery-service --probe                 read firmware state and BIOS inventory\n\
           winbattery-service --status                one read, no write, print status JSON\n\
           winbattery-service --once [--apply]        one enforcement tick, optionally write\n\
           winbattery-service --run  [--apply]        enforcement loop every 5 seconds\n\
           winbattery-service --restore               set firmware back to auto\n\
           winbattery-service --install               install the auto-start Windows service\n\
           winbattery-service --uninstall             remove the Windows service\n\
           winbattery-service --client status         query the running service\n\
           winbattery-service --client band --stop 80 set the band through the pipe\n\
           winbattery-service --client policy --policy always\n\
           winbattery-service --client diagnostics    full diagnostics JSON\n\
           winbattery-service --client export         write a diagnostics bundle\n\
         \n\
         Options:\n\
           --stop N                            stop threshold, default 80\n\
           --policy automatic|always|monitor-only\n\
           --apply                             allow firmware writes\n\
         \n\
         Diagnostics:\n\
           winbattery-service --instances             list HP BIOS WMI instances\n\
           winbattery-service --debug-bios            list raw BIOS property types"
    );
}
