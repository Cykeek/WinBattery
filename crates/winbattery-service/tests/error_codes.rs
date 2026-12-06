use winbattery_core::error_codes::DiagnosticCode;

#[test]
fn catalog_has_unique_figma_codes_and_troubleshooting_entries() {
    let docs = include_str!("../../../ERROR_CODES.md");
    let mut seen = std::collections::HashSet::new();
    for code in DiagnosticCode::ALL {
        let text = code.to_string();
        assert_eq!(text.len(), 5, "{text}");
        assert!(text.starts_with("0x"));
        assert!(
            text[2..]
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
        );
        assert!(seen.insert(text.clone()), "duplicate {text}");
        assert!(
            docs.contains(&format!("| `{text}` |")),
            "undocumented {text}"
        );
        let wire = serde_json::to_string(code).unwrap();
        assert_eq!(wire, format!("\"{text}\""));
        assert_eq!(
            serde_json::from_str::<DiagnosticCode>(&wire).unwrap(),
            *code
        );
    }
}

#[test]
fn additive_error_code_accepts_legacy_and_future_payloads() {
    use winbattery_core::ipc::Response;
    let legacy: Response = serde_json::from_str(r#"{"type":"error","message":"legacy"}"#).unwrap();
    assert!(matches!(legacy, Response::Error { code: None, .. }));
    let future: Response =
        serde_json::from_str(r#"{"type":"error","message":"future","code":"0xFFE"}"#).unwrap();
    assert!(matches!(
        future,
        Response::Error {
            code: Some(DiagnosticCode::Internal),
            ..
        }
    ));
}

#[test]
fn typed_status_conditions_keep_deduplicated_cause_codes() {
    use winbattery_core::ipc::StatusSnapshot;
    let mut status: StatusSnapshot = serde_json::from_value(serde_json::json!({
        "protocol_version":3,"service_version":"test","provider":"test","state":null,
        "band_stop":80,"band_resume":75,"policy":"always","effective":"monitor",
        "conflict":{"state":"degraded","since_ms":1,"reason":"bios_override"},
        "bios_features":[],"last_error":"test","last_error_code":"0x503","provider_error_code":"0x503",
        "inventory_error_code":"0x701","record":{"state":"unreadable","seq":0,"saved_at_ms":0,"incident_at_ms":1},"updated_at_ms":0
    })).unwrap();
    assert_eq!(
        status.diagnostic_codes(100),
        vec![
            DiagnosticCode::ReadBackUnavailable,
            DiagnosticCode::BiosInventory,
            DiagnosticCode::BiosOverride,
            DiagnosticCode::HistoryModified,
            DiagnosticCode::HistoryUnreadable
        ]
    );
    status.last_error = None;
    assert!(
        status
            .diagnostic_codes(100)
            .contains(&DiagnosticCode::StaleTelemetry)
    );
}
