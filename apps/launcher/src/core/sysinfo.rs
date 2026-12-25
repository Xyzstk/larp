// SPDX-License-Identifier: GPL-3.0-or-later
//! What a bug report needs to know about the PC, read without child processes.

use super::gpu::GpuInfo;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub os: String,
    pub cpu: String,
    pub ram_mb: u64,
    pub(crate) preflight: super::preflight::PreflightInfo,
}

#[cfg(windows)]
pub fn read() -> SystemInfo {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let os = hklm
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .map(|k| {
            let s = |n: &str| k.get_value::<String, _>(n).unwrap_or_default();
            let build: u32 = s("CurrentBuild").parse().unwrap_or(0);
            // The registry still says "Windows 10" on Windows 11; the build number tells them apart.
            let name = if build >= 22_000 {
                s("ProductName").replace("Windows 10", "Windows 11")
            } else {
                s("ProductName")
            };
            format!("{name} {} (build {build})", s("DisplayVersion"))
        })
        .unwrap_or_else(|_| "Windows".into());
    let cpu = hklm
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        .and_then(|k| k.get_value::<String, _>("ProcessorNameString"))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let ram_mb = {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: MEMORYSTATUSEX is plain data; dwLength is set as the API requires.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) != 0 {
                m.ullTotalPhys >> 20
            } else {
                0
            }
        }
    };
    let preflight = super::preflight::read();
    SystemInfo {
        os,
        cpu,
        ram_mb,
        preflight,
    }
}

#[cfg(not(windows))]
pub fn read() -> SystemInfo {
    let file = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let field = |text: &str, key: &str, sep: char| {
        text.lines().find_map(|l| {
            l.strip_prefix(key)?
                .trim_start()
                .strip_prefix(sep)
                .map(|v| v.trim().trim_matches('"').to_owned())
        })
    };
    let os = field(&file("/etc/os-release"), "PRETTY_NAME", '=').unwrap_or_else(|| "Linux".into());
    let kernel = file("/proc/sys/kernel/osrelease");
    let cpu = field(&file("/proc/cpuinfo"), "model name", ':').unwrap_or_default();
    let ram_mb = field(&file("/proc/meminfo"), "MemTotal", ':')
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        >> 10;
    SystemInfo {
        os: format!("{os} (kernel {})", kernel.trim()),
        cpu,
        ram_mb,
        ..SystemInfo::default()
    }
}

/// The text of `system-info.txt` in a report bundle.
pub fn report(sys: &SystemInfo, gpu: &GpuInfo, build_line: &str, profile: &str) -> String {
    let mut out = format!(
        "LarpCity Launcher {}\r\nLARP build: {}\r\nProfile: {}\r\nSystem: {}\r\nProcessor: {}\r\nMemory: {} MB\r\n",
        crate::APP_VERSION,
        if build_line.is_empty() {
            "unknown"
        } else {
            build_line
        },
        profile,
        sys.os,
        sys.cpu,
        sys.ram_mb
    );
    let on_off =
        |value: Option<bool>| value.map_or("unknown", |enabled| if enabled { "on" } else { "off" });
    out.push_str(&format!(
        "VBS: {}\r\nHVCI: {}\r\nPower Saver: {}\r\n",
        on_off(sys.preflight.vbs_enabled),
        on_off(sys.preflight.hvci_enabled),
        on_off(sys.preflight.power_saver_active),
    ));
    if gpu.adapters.is_empty() {
        out.push_str("Graphics: none recognised\r\n");
    }
    for a in &gpu.adapters {
        out.push_str(&format!(
            "Graphics: {} ({}, {} MB, driver {})\r\n",
            a.name,
            a.vendor.label(),
            a.vram >> 20,
            if a.driver.is_empty() {
                "unknown"
            } else {
                &a.driver
            }
        ));
    }
    out
}

/// What to tell the player when no OpenGL driver can draw the launcher's window.
pub const NO_OPENGL: &str = if cfg!(windows) {
    "The launcher cannot open its window: Windows offers no usable OpenGL driver. Install the newest driver from your graphics card's maker, then start the launcher again. LARP itself does not need the launcher: its own start files work without it."
} else {
    "The launcher cannot open its window: no usable OpenGL driver was found. On NixOS, start it through nix-ld or steam-run, so that it finds the system's graphics driver; elsewhere, install your card's OpenGL driver (Mesa or NVIDIA). LARP itself does not need the launcher: run.sh starts the game without it."
};

/// What to tell the player when OpenGL is there but failed with `error`.
pub fn opengl_failed(error: &str) -> String {
    let start = if cfg!(windows) { "its own start files work" } else { "run.sh starts the game" };
    format!(
        "The launcher cannot open its window: OpenGL failed to start ({error}). LARP itself does not need the launcher: {start} without it."
    )
}

/// Linux on X11: the window library ends the program without a word when
/// `libxkbcommon-x11` cannot be loaded. `loads` says whether a library of a given
/// file name can be. The answer is what to tell the player, or `None` when the
/// window can be opened; under Wayland the library is not needed.
pub fn missing_window_library(wayland: bool, loads: &dyn Fn(&str) -> bool) -> Option<String> {
    const NAMES: [&str; 2] = ["libxkbcommon-x11.so.0", "libxkbcommon-x11.so"];
    if wayland || NAMES.iter().any(|name| loads(name)) {
        return None;
    }
    Some(
        "The launcher cannot open its window: the library libxkbcommon-x11 is not installed. Install the package libxkbcommon-x11-0 (Debian, Ubuntu) or libxkbcommon-x11 (Fedora, Arch), then start the launcher again."
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::gpu::{Adapter, Vendor};

    #[test]
    fn a_failed_opengl_start_names_the_error_and_blames_no_driver() {
        let said = opengl_failed("the context is lost");
        assert!(said.contains("(the context is lost)"), "{said}");
        assert!(!said.contains("driver"), "{said}");
        assert!(NO_OPENGL.contains("driver"));
    }

    #[test]
    fn a_missing_window_library_is_said_before_the_window_is_opened() {
        assert_eq!(missing_window_library(true, &|_| false), None);
        assert_eq!(
            missing_window_library(false, &|name| name == "libxkbcommon-x11.so.0"),
            None
        );
        let said = missing_window_library(false, &|_| false).unwrap();
        assert!(
            said.contains("libxkbcommon-x11-0") && said.contains("start the launcher again"),
            "{said}"
        );
    }

    #[test]
    fn reads_this_pc_and_formats_a_report() {
        let sys = read();
        assert!(!sys.os.is_empty());
        assert!(sys.ram_mb > 256, "{sys:?}");
        let gpu = GpuInfo::from_adapters(vec![Adapter {
            name: "Example GPU".into(),
            vendor: Vendor::Amd,
            vram: 8 << 30,
            driver: "1.2".into(),
        }]);
        let text = report(&sys, &gpu, "LarpCity v1", "Series X");
        assert!(
            text.contains("LARP build: LarpCity v1")
                && text.contains("Graphics: Example GPU (AMD, 8192 MB, driver 1.2)")
        );
        assert!(
            report(&sys, &GpuInfo::default(), "", "Series S").contains("Graphics: none recognised")
        );
    }
}

#[cfg(test)]
#[path = "sysinfo_preflight_tests.rs"]
mod preflight_report_tests;
