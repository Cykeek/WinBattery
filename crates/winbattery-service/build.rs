include!("../../build/version_resource.rs");

fn main() {
    embed(
        "WinBattery",
        "winbattery-service.exe",
        "WinBattery service",
        "winbattery-service",
        "Cykeek",
    );
}
