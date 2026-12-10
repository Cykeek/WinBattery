// WinBattery is a Windows service: the SCM, WMI and the named pipe are the
// program, not a portability layer. A non-Windows build is refused here rather
// than failing later at a missing Win32 symbol.
#[cfg(not(windows))]
compile_error!(
    "WinBattery targets Windows only: the service registers with the SCM and reads WMI."
);

mod appusage;
mod client;
mod diagtrack;
mod energy;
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
use winbattery_core::conflict::ConflictResolution;
use winbattery_core::ipc::{Request, Response};
use winbattery_core::policy::BiosPolicy;
use winbattery_core::provider::ChargeControl;

fn main() -> anyhow::Result<()> {
    log::init();
    log::install_panic_hook();
    log::detailed(
        winbattery_core::devlog::Level::Info,
        "service.start",
        "process starting",
        None,
        None,
        None,
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "dev_logs": log::enabled(),
        }),
    );
    let result = run();
    log::flush();
    result
}

fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    validate_args(&args)?;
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
        anyhow::bail!("production pipe probing is disabled; run the isolated transport tests");
    }

    if has("--client") {
        let action = value_after(&args, "--client").unwrap_or_else(|| "status".to_string());
        let request = match action.as_str() {
            "status" => Request::GetStatus,
            "diagnostics" => Request::GetDiagnostics,
            "band" => Request::SetBand {
                stop: parse_stop(&args)?.ok_or_else(|| anyhow::anyhow!("band requires --stop"))?,
            },
            "policy" => Request::SetPolicy {
                policy: parse_policy(&args)?
                    .ok_or_else(|| anyhow::anyhow!("policy requires --policy"))?,
            },
            "resolve" => Request::ResolveConflict {
                resolution: match value_after(&args, "--resolution").as_deref() {
                    Some("retry") => ConflictResolution::Retry,
                    Some("use-bios") => ConflictResolution::UseBios,
                    _ => anyhow::bail!("resolution must be retry or use-bios"),
                },
            },
            "restore" => Request::RestoreAuto,
            "apply" => Request::ApplyOnce,
            "export" => Request::ExportDiagnostics,
            other => {
                anyhow::bail!("unknown client request: {other}");
            }
        };

        crate::log::info("service.client_request", format!("client request {action}"));
        let runtime = tokio::runtime::Runtime::new()?;
        let response: Response = runtime.block_on(client::request(&request))?;
        return print_response(response);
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
        let runtime = tokio::runtime::Runtime::new()?;
        let response = runtime.block_on(client::request(&Request::RestoreAuto))?;
        return print_response(response);
    }

    if has("--status") || has("--apply") {
        let runtime = tokio::runtime::Runtime::new()?;
        let request = if has("--apply") {
            Request::ApplyOnce
        } else {
            Request::GetStatus
        };
        return print_response(runtime.block_on(client::request(&request))?);
    }

    let settings = settings::load_checked()?;
    let stop = parse_stop(&args)?.unwrap_or(settings.stop);
    let policy = parse_policy(&args)?.unwrap_or(settings.policy);

    if has("--run") {
        return service::run_console(stop, policy, false, false);
    }

    if has("--once") {
        return service::run_console(stop, policy, false, true);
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

fn parse_policy(args: &[String]) -> anyhow::Result<Option<BiosPolicy>> {
    match value_after(args, "--policy").as_deref() {
        Some("always") => Ok(Some(BiosPolicy::Always)),
        Some("monitor-only") | Some("monitor") => Ok(Some(BiosPolicy::MonitorOnly)),
        Some("automatic") => Ok(Some(BiosPolicy::Automatic)),
        None => Ok(None),
        Some(value) => anyhow::bail!("invalid policy: {value}"),
    }
}

fn parse_stop(args: &[String]) -> anyhow::Result<Option<u8>> {
    let Some(value) = value_after(args, "--stop") else {
        return Ok(None);
    };
    let stop: u8 = value
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid stop: {value}"))?;
    anyhow::ensure!(
        (winbattery_core::band::MIN_STOP..=winbattery_core::band::MAX_STOP).contains(&stop),
        "stop must be 80..=95"
    );
    Ok(Some(stop))
}

fn validate_args(args: &[String]) -> anyhow::Result<()> {
    if args.is_empty() {
        return Ok(());
    }
    let commands = [
        "--help",
        "-h",
        "--console",
        "--install",
        "--uninstall",
        "--pipe-test",
        "--client",
        "--instances",
        "--debug-bios",
        "--probe",
        "--restore",
        "--run",
        "--once",
        "--status",
    ];
    let mut command = None;
    let mut seen = std::collections::HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        anyhow::ensure!(seen.insert(flag), "duplicate option: {flag}");
        if commands.contains(&flag) {
            anyhow::ensure!(
                command.replace(flag).is_none(),
                "choose exactly one command"
            );
        } else {
            anyhow::ensure!(
                ["--stop", "--policy", "--resolution", "--apply"].contains(&flag),
                "unknown option: {flag}"
            );
        }
        if ["--stop", "--policy", "--resolution", "--client"].contains(&flag) {
            index += 1;
            anyhow::ensure!(
                args.get(index)
                    .is_some_and(|value| !value.is_empty() && !value.starts_with('-')),
                "missing value for {flag}"
            );
        }
        index += 1;
    }
    let command = command.ok_or_else(|| anyhow::anyhow!("a command is required"))?;
    let client = value_after(args, "--client");
    if command == "--client" {
        anyhow::ensure!(
            matches!(
                client.as_deref(),
                Some(
                    "status"
                        | "diagnostics"
                        | "band"
                        | "policy"
                        | "resolve"
                        | "restore"
                        | "export"
                        | "apply"
                )
            ),
            "unknown client request"
        );
        if client.as_deref() == Some("band") {
            anyhow::ensure!(seen.contains("--stop"), "band requires --stop");
        }
        if client.as_deref() == Some("policy") {
            anyhow::ensure!(seen.contains("--policy"), "policy requires --policy");
        }
        if client.as_deref() == Some("resolve") {
            anyhow::ensure!(
                seen.contains("--resolution"),
                "resolve requires --resolution"
            );
        }
    }
    if seen.contains("--stop") {
        anyhow::ensure!(
            matches!(command, "--once" | "--run") || client.as_deref() == Some("band"),
            "--stop is not valid for this command"
        );
    }
    if seen.contains("--policy") {
        anyhow::ensure!(
            matches!(command, "--once" | "--run") || client.as_deref() == Some("policy"),
            "--policy is not valid for this command"
        );
    }
    if seen.contains("--resolution") {
        anyhow::ensure!(
            client.as_deref() == Some("resolve"),
            "--resolution requires --client resolve"
        );
        anyhow::ensure!(
            matches!(
                value_after(args, "--resolution").as_deref(),
                Some("retry" | "use-bios")
            ),
            "resolution must be retry or use-bios"
        );
    }
    if seen.contains("--apply") {
        anyhow::ensure!(
            command == "--once",
            "--apply requires --once; the service owns the enforcement loop"
        );
        anyhow::ensure!(
            !seen.contains("--stop") && !seen.contains("--policy"),
            "--apply uses the service settings; use --client band or policy separately"
        );
    }
    parse_stop(args)?;
    parse_policy(args)?;
    Ok(())
}

fn print_response(response: Response) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(&response)?);
    match response {
        Response::Error { message, code } => anyhow::bail!(
            "{}: {message}",
            code.unwrap_or(winbattery_core::error_codes::DiagnosticCode::Internal)
        ),
        Response::Mutation(outcome) if !outcome.completed => anyhow::bail!(outcome.message),
        Response::TelemetryCollection {
            error: Some(error), ..
        } => anyhow::bail!(error),
        _ => Ok(()),
    }
}

fn print_help() {
    println!(
        "WinBattery service\n\
         \n\
         Usage:\n\
           winbattery-service                         run as a Windows service (SCM)\n\
            winbattery-service --console               disabled; use the installed service\n\
           winbattery-service --probe                 read firmware state and BIOS inventory\n\
            winbattery-service --status                query status through the service\n\
            winbattery-service --once                  read-only observer; no record writes\n\
            winbattery-service --once --apply          ask the service to apply its settings\n\
            winbattery-service --run                   read-only observer loop\n\
            winbattery-service --restore               ask the service to restore auto\n\
            winbattery-service --install               disabled; use the elevated app\n\
           winbattery-service --uninstall             remove the Windows service\n\
           winbattery-service --client status         query the running service\n\
           winbattery-service --client band --stop 80 set the band through the pipe\n\
           winbattery-service --client policy --policy always\n\
            winbattery-service --client diagnostics    full diagnostics JSON\n\
            winbattery-service --client export         write a diagnostics bundle\n\
            winbattery-service --client apply          apply the service's loaded settings\n\
            winbattery-service --client resolve --resolution retry|use-bios\n\
         \n\
         Options:\n\
            --stop N                            80..=95; observer default: checked settings\n\
           --policy automatic|always|monitor-only\n\
            --apply                             only with --once; no local settings overrides\n\
         \n\
         Diagnostics:\n\
           winbattery-service --instances             list HP BIOS WMI instances\n\
           winbattery-service --debug-bios            list raw BIOS property types"
    );
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn invalid_policy_is_not_silently_automatic() {
        assert!(parse_policy(&args(&["--policy", "typo"])).is_err());
    }

    #[test]
    fn stop_rejects_parse_and_range_errors() {
        assert!(parse_stop(&args(&["--stop", "oops"])).is_err());
        assert!(parse_stop(&args(&["--stop", "79"])).is_err());
        assert_eq!(parse_stop(&args(&["--stop", "95"])).unwrap(), Some(95));
    }

    #[test]
    fn direct_apply_requires_once_and_uses_service_settings() {
        assert!(validate_args(&args(&["--run", "--apply"])).is_err());
        assert!(validate_args(&args(&["--once", "--apply", "--stop", "90"])).is_err());
        assert!(validate_args(&args(&["--once", "--apply"])).is_ok());
    }

    #[test]
    fn incomplete_mutation_outcome_is_an_error() {
        let result = print_response(Response::Mutation(winbattery_core::ipc::MutationOutcome {
            code: None,
            completed: false,
            persistence: winbattery_core::ipc::MutationStep::Succeeded,
            firmware: winbattery_core::ipc::MutationStep::Unknown,
            read_back: winbattery_core::ipc::MutationStep::Unknown,
            message: "not verified".into(),
        }));
        assert!(result.is_err());
    }

    #[test]
    fn invalid_and_conflicting_cli_options_are_rejected() {
        assert!(validate_args(&args(&["--client", "band", "--stop", "x"])).is_err());
        assert!(validate_args(&args(&["--client", "resolve", "--resolution", "typo"])).is_err());
        assert!(validate_args(&args(&["--status", "--restore"])).is_err());
        assert!(validate_args(&args(&["--client", "apply"])).is_ok());
    }
}
