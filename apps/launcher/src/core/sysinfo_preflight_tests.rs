use super::*;

#[test]
fn system_report_includes_security_and_power_preflight_state() {
    let sys = SystemInfo {
        preflight: super::super::preflight::PreflightInfo {
            vbs_enabled: Some(true),
            hvci_enabled: Some(false),
            power_saver_active: Some(true),
        },
        ..SystemInfo::default()
    };
    let text = report(&sys, &GpuInfo::default(), "", "Default");
    assert!(text.contains("VBS: on"));
    assert!(text.contains("HVCI: off"));
    assert!(text.contains("Power Saver: on"));
}
