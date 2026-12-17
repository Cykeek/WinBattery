use crate::bios::{BiosFeature, BiosFeatureKind, BiosInventory, BiosSetting};

const CHARGE_LIMIT_NAMES: &[&str] = &[
    "adaptive battery extender",
    "adaptive battery optimizer",
    "adaptive charging",
    "battery care function",
    "battery care",
    "battery health manager",
    "battery health charging",
    "battery health mode",
    "maximize battery health",
    "maximise battery health",
    "battery charge limit",
    "charge limit",
    "charging limit",
    "charge threshold",
    "charging threshold",
    "charge control",
    "conservation mode",
    "battery conservation",
    "battery charge configuration",
    "battery charge control",
    "battery charge",
];

pub fn is_battery_related(name: &str) -> bool {
    let name = normalize(name);
    let base = name.strip_suffix(" status").unwrap_or(&name);
    CHARGE_LIMIT_NAMES.contains(&base) || name == "battery remaining time"
}

pub fn normalize(name: &str) -> String {
    name.trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_on_off(value: &str) -> Option<bool> {
    match normalize(value).as_str() {
        "enable" | "enabled" | "on" | "yes" | "activated" | "available" => Some(true),
        "disable" | "disabled" | "off" | "no" | "not activated" => Some(false),
        _ => None,
    }
}

fn is_charge_limit_base(name: &str) -> bool {
    CHARGE_LIMIT_NAMES.contains(&name)
        || (name.contains("charge") && (name.contains("limit") || name.contains("threshold")))
        || (name.contains("battery") && (name.contains("health") || name.contains("care")))
}

pub fn parse_feature_state(value: &str) -> Option<bool> {
    parse_on_off(value)
}

pub fn classify_name(name: &str) -> BiosFeatureKind {
    let n = normalize(name);
    if n.is_empty() {
        return BiosFeatureKind::Other;
    }
    if let Some(base) = n.strip_suffix(" status") {
        if is_charge_limit_base(base) {
            return BiosFeatureKind::ChargeStatus;
        }
    }
    if is_charge_limit_base(&n) {
        return BiosFeatureKind::ChargeLimit;
    }
    if n == "battery remaining time" {
        return BiosFeatureKind::DisplayOnly;
    }
    if n.contains("fan") || n.contains("thermal") || n.contains("cooling") {
        return BiosFeatureKind::Thermal;
    }
    if n.contains("secure boot") || n.contains("tpm") || n.contains("password") {
        return BiosFeatureKind::Security;
    }
    BiosFeatureKind::Other
}

fn slug(name: &str) -> String {
    normalize(name)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn to_feature(setting: &BiosSetting, kind: BiosFeatureKind) -> BiosFeature {
    let parsed = parse_on_off(&setting.current);
    BiosFeature {
        id: slug(&setting.name),
        name: setting.name.trim().to_string(),
        kind,
        current: setting.current.trim().to_string(),
        possible: setting.possible.clone(),
        enabled: parsed.unwrap_or(false),
        enabled_known: parsed.is_some(),
        status: None,
        read_only: setting.read_only,
    }
}

pub fn charge_features(inventory: &BiosInventory) -> Vec<BiosFeature> {
    let mut limits: Vec<BiosFeature> = inventory
        .named()
        .filter(|s| classify_name(&s.name) == BiosFeatureKind::ChargeLimit)
        .map(|s| to_feature(s, BiosFeatureKind::ChargeLimit))
        .collect();

    for setting in inventory.named() {
        if classify_name(&setting.name) != BiosFeatureKind::ChargeStatus {
            continue;
        }
        let base = normalize(&setting.name)
            .trim_end_matches(" status")
            .to_string();
        if let Some(feature) = limits.iter_mut().find(|f| normalize(&f.name) == base) {
            feature.status = Some(setting.current.trim().to_string());
        }
    }

    limits
}

pub fn all_features(inventory: &BiosInventory) -> Vec<BiosFeature> {
    inventory
        .named()
        .map(|s| {
            let kind = classify_name(&s.name);
            to_feature(s, kind)
        })
        .filter(|f| f.kind != BiosFeatureKind::Other)
        .collect()
}

#[cfg(test)]
#[path = "tests/classify.rs"]
mod tests;
