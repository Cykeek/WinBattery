// The service shows its product name in services.msc and in the file's
// Properties, so the resource names the product, not the executable.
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
