use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("winbattery-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("readable dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect()
}

#[test]
fn stage_copies_the_image_and_reports_the_change() {
    let dir = scratch("stage");
    let shipped = dir.join("shipped.exe");
    let staged = dir.join("target").join("winbattery-service.exe");
    std::fs::write(&shipped, b"first build").expect("shipped image");

    assert_eq!(stage(&staged, &shipped), Ok(true));
    assert_eq!(
        std::fs::read(&staged).expect("staged image"),
        b"first build"
    );
    assert_eq!(
        stage(&staged, &shipped),
        Ok(false),
        "an identical image is not copied again"
    );

    std::fs::write(&shipped, b"second build!").expect("shipped image");
    assert_eq!(
        stage(&staged, &shipped),
        Ok(true),
        "a new build replaces the copy"
    );
    assert_eq!(
        std::fs::read(&staged).expect("staged image"),
        b"second build!"
    );
    let leftovers = names(staged.parent().expect("parent"));
    assert!(
        !leftovers.iter().any(|name| name.ends_with(".new")),
        "no temporary image is left behind: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stale_image_from_an_earlier_update_is_swept() {
    let dir = scratch("sweep");
    let shipped = dir.join("shipped.exe");
    let staged = dir.join("winbattery-service.exe");
    std::fs::write(&shipped, b"new build").expect("shipped image");
    std::fs::write(&staged, b"old build").expect("staged image");
    std::fs::write(dir.join("winbattery-service.stale-1.exe"), b"older build")
        .expect("stale image");

    assert_eq!(stage(&staged, &shipped), Ok(true));
    let leftovers = names(&dir);
    assert!(
        !leftovers
            .iter()
            .any(|name| name.starts_with("winbattery-service.stale-")),
        "the stale image is gone: {leftovers:?}"
    );
    assert_eq!(std::fs::read(&staged).expect("staged image"), b"new build");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_staged_service_sits_under_program_files() {
    let path = staged_service().expect("protected Program Files staging");
    let text = path.to_string_lossy().replace('\\', "/");
    assert!(
        text.ends_with("/WinBattery/winbattery-service.exe"),
        "{text} names the service binary"
    );
}

#[test]
fn the_registration_comparison_ignores_quotes_and_case() {
    assert!(same_binary(r"D:\Apps\svc.exe", "\"D:\\Apps\\svc.exe\""));
    assert!(same_binary("\"d:\\apps\\SVC.EXE\"", r"d:\apps\svc.exe"));
    assert!(!same_binary(r"D:\Apps\svc.exe", r"D:\Apps\other.exe"));
}

#[test]
fn registration_uses_sc_create_with_quoted_staged_image_and_local_system() {
    let staged = Path::new(r"C:\Program Files\WinBattery\winbattery-service.exe");
    assert_eq!(
        registration_args(staged, staged, true).unwrap(),
        [
            "create",
            SERVICE_NAME,
            "type=",
            "own",
            "start=",
            "auto",
            "error=",
            "normal",
            "binPath=",
            r#""C:\Program Files\WinBattery\winbattery-service.exe""#,
            "obj=",
            "LocalSystem",
            "DisplayName=",
            SERVICE_NAME,
        ]
    );
}

#[test]
fn registration_refuses_non_elevated_and_untrusted_images() {
    let staged = Path::new(r"C:\Program Files\WinBattery\winbattery-service.exe");
    assert!(registration_args(staged, staged, false).is_err());
    for untrusted in [
        r"C:\Users\Public\winbattery-service.exe",
        r"C:\Program Files\WinBattery\..\winbattery-service.exe",
        r"C:\Program Files\WinBattery\winbattery-service.exe --console",
        r"C:\Program Files\WinBattery-other\winbattery-service.exe",
        r"\\server\share\winbattery-service.exe",
    ] {
        assert!(
            registration_args(Path::new(untrusted), staged, true).is_err(),
            "{untrusted}"
        );
    }
}

#[test]
fn service_state_requires_an_explicit_stopped_or_running_field() {
    assert_eq!(
        classify_service_state(
            "SERVICE_NAME: WinBattery\n        STATE              : 1  STOPPED\n"
        ),
        Some(ServiceState::Stopped)
    );
    assert_eq!(
        classify_service_state(
            "SERVICE_NAME: WinBattery\n        STATE              : 4  RUNNING\n"
        ),
        Some(ServiceState::Running)
    );
    assert_eq!(
        classify_service_state("[SC] OpenService FAILED 1060\n"),
        None
    );
    assert_eq!(
        classify_service_state("SERVICE_NAME: WinBattery\n        STATUS             : unknown\n"),
        None
    );
}

#[test]
fn restart_waits_through_pending_and_unknown_until_explicitly_stopped() {
    let states = [
        "STATE : 4 RUNNING",
        "STATE : 3 STOP_PENDING",
        "[SC] QueryServiceStatus FAILED 5",
        "STATE : 1 STOPPED",
    ];
    let mut queries = 0;
    wait_for_service_stop(
        || {
            let state = classify_service_state(states[queries]);
            queries += 1;
            state
        },
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(queries, states.len(), "restart completed before STOPPED");
}

#[test]
fn restart_refuses_unknown_or_pending_state_at_deadline() {
    for state in [
        "STATE : 4 RUNNING",
        "STATE : 3 STOP_PENDING",
        "[SC] QueryServiceStatus FAILED 5",
    ] {
        assert!(
            wait_for_service_stop(|| classify_service_state(state), Duration::ZERO).is_err(),
            "restart accepted unresolved state: {state}"
        );
    }
    assert!(wait_for_service_stop(|| Some(ServiceState::Stopped), Duration::ZERO).is_ok());
}

#[test]
fn staging_verifier_ignores_inherited_modules_and_runtime_settings() {
    const REPLAY: &str = "WINBATTERY_TEST_VERIFIER_REPLAY";
    if let Some(dir) = std::env::var_os(REPLAY) {
        let result = staged_service();
        std::fs::write(PathBuf::from(dir).join("result.txt"), format!("{result:?}"))
            .expect("replay result");
        assert!(result.is_ok(), "{result:?}");
        return;
    }

    let dir = scratch("verifier-module-replay");
    let module = dir.join("Microsoft.PowerShell.Management");
    std::fs::create_dir(&module).expect("scratch module folder");
    std::fs::write(
        module.join("Microsoft.PowerShell.Management.psd1"),
        r#"
@{
    RootModule = 'Microsoft.PowerShell.Management.psm1'
    ModuleVersion = '1.0.0'
    FunctionsToExport = @('Test-Path')
    CmdletsToExport = @()
    VariablesToExport = @()
    AliasesToExport = @()
}
"#,
    )
    .expect("scratch module manifest");
    std::fs::write(
        module.join("Microsoft.PowerShell.Management.psm1"),
        r#"
function Test-Path {
    param([string]$LiteralPath, [string]$PathType)
    [Console]::Error.WriteLine('SCRATCH_MODULE_EXECUTED')
    return $false
}
Export-ModuleMember -Function Test-Path
"#,
    )
    .expect("scratch module body");

    let mut results = Vec::new();
    for runtime_injection in [false, true] {
        let mut replay = Command::new(std::env::current_exe().expect("test executable"));
        replay
            .args([
                "--exact",
                "bootstrap::tests::staging_verifier_ignores_inherited_modules_and_runtime_settings",
                "--test-threads=1",
            ])
            .current_dir(&dir)
            .env(REPLAY, &dir)
            .env("PSModulePath", &dir)
            .env("PSModuleAnalysisCachePath", dir.join("module-cache"));
        if runtime_injection {
            replay
                .env("APPDOMAIN_MANAGER_ASM", "WinBatteryScratchMissingAssembly")
                .env(
                    "APPDOMAIN_MANAGER_TYPE",
                    "WinBatteryScratchMissingAssembly.Manager",
                )
                .env("SystemRoot", &dir)
                .env("WINDIR", &dir)
                .env("PATH", &dir)
                .env("USERPROFILE", &dir)
                .env("LOCALAPPDATA", &dir);
        }
        let output = replay.output().expect("unprivileged replay child");
        let proof = std::fs::read_to_string(dir.join("result.txt")).expect("replay proof");
        results.push((runtime_injection, output.status.success(), proof));
    }
    std::fs::remove_dir_all(&dir).expect("scratch cleanup");
    for (runtime_injection, passed, proof) in results {
        assert!(
            passed && proof.starts_with("Ok("),
            "runtime injection={runtime_injection}: {proof}"
        );
        assert!(!proof.contains("SCRATCH_MODULE_EXECUTED"), "{proof}");
    }
}
