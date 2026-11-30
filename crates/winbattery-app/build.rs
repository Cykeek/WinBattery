// Task Manager, Explorer's Properties and the app's own file show WinBattery
// because the binary carries this name, not because the window says it.
include!("../../build/version_resource.rs");

fn main() {
    embed(
        "WinBattery",
        "winbattery-app.exe",
        "WinBattery charge limit",
        "winbattery-app",
        "Cykeek",
    );
}
