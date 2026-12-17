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
