// SPDX-License-Identifier: GPL-3.0-or-later
//! Graphics card detection. Read once from the registry (Windows) or sysfs
//! (Linux), with no child process, and cached for the life of the program.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Unknown,
}

impl Vendor {
    pub fn from_pci_id(id: u32) -> Vendor {
        match id {
            0x10de => Vendor::Nvidia,
            0x1002 | 0x1022 => Vendor::Amd,
            0x8086 => Vendor::Intel,
            _ => Vendor::Unknown,
        }
    }
    pub fn from_setting(s: &str) -> Option<Vendor> {
        match s.trim().to_ascii_lowercase().as_str() {
            "nvidia" => Some(Vendor::Nvidia),
            "amd" => Some(Vendor::Amd),
            "arc" | "intel" => Some(Vendor::Intel),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
            Vendor::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub vendor: Vendor,
    /// Dedicated video memory in bytes; 0 when the system does not say.
    pub vram: u64,
    pub driver: String,
}

impl Adapter {
    /// A card of its own, as opposed to graphics built into the processor.
    pub fn is_discrete(&self) -> bool {
        let n = self.name.to_ascii_lowercase();
        match self.vendor {
            Vendor::Nvidia => true,
            Vendor::Amd => {
                let integrated_name = n.ends_with("radeon(tm) graphics")
                    || n.ends_with("radeon graphics")
                    || n.contains("vega")
                    || n.contains("radeon(tm) 6")
                    || n.contains("radeon(tm) 7")
                    || n.contains("radeon(tm) 8");
                !integrated_name || self.vram >= 3 << 30
            }
            // Arc A/B-series cards are "Arc(TM) A770", "Arc(TM) B580"; "Arc(TM) Graphics",
            // UHD, Iris and HD are built into the processor.
            Vendor::Intel => {
                n.split("arc").nth(1).is_some_and(|rest| {
                    let model = rest.trim_start_matches("(tm)").trim_start();
                    let mut c = model.chars();
                    // "Arc A-series" is the name given on Linux, where only the id is known.
                    matches!(c.next(), Some('a' | 'b' | 'c'))
                        && c.next().is_some_and(|d| d.is_ascii_digit() || d == '-')
                }) || self.vram >= 3 << 30
            }
            Vendor::Unknown => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuInfo {
    /// Every real adapter found, the one LARP will most likely run on first.
    pub adapters: Vec<Adapter>,
}

impl GpuInfo {
    /// Orders adapters: a discrete card before built-in graphics, then by memory.
    /// Software and remote-display adapters (unknown vendor) are dropped.
    pub fn from_adapters(mut adapters: Vec<Adapter>) -> GpuInfo {
        adapters.retain(|a| a.vendor != Vendor::Unknown);
        adapters.sort_by(|a, b| (b.is_discrete(), b.vram).cmp(&(a.is_discrete(), a.vram)));
        adapters.dedup_by(|a, b| a.name == b.name && a.vram == b.vram);
        GpuInfo { adapters }
    }
    pub fn primary(&self) -> Option<&Adapter> {
        self.adapters.first()
    }
    pub fn vendor(&self) -> Vendor {
        self.primary().map_or(Vendor::Unknown, |a| a.vendor)
    }
    pub fn summary(&self) -> String {
        match self.primary() {
            Some(a) if a.vram > 0 => format!("{} ({} GB)", a.name, (a.vram + (1 << 29)) >> 30),
            Some(a) => a.name.clone(),
            None => "No graphics card recognised".into(),
        }
    }
}

/// Parses `PCI\VEN_10DE&DEV_2684&...` (Windows) or `0x10de` (sysfs).
pub fn parse_vendor_id(text: &str) -> Option<u32> {
    let upper = text.to_ascii_uppercase();
    let hex = match upper.find("VEN_") {
        Some(i) => &upper[i + 4..],
        None => upper.trim().trim_start_matches("0X"),
    };
    let digits: String = hex.chars().take_while(char::is_ascii_hexdigit).collect();
    u32::from_str_radix(&digits, 16)
        .ok()
        .filter(|_| !digits.is_empty())
}

/// Intel's cards of their own, by PCI device id: Arc A-series (0x56xx) and
/// B-series (0xE2xx). Any other Intel id is graphics built into a processor.
pub fn intel_card_series(device: u32) -> Option<char> {
    match device >> 8 {
        0x56 => Some('A'),
        0xE2 => Some('B'),
        _ => None,
    }
}

/// A name for a card on Linux, where sysfs gives ids and no name. `device` is the
/// id as sysfs has it (`0x56a0`). Intel's drivers do not say how much memory a
/// card has (AMD's does), so an Intel card is known by its id.
pub fn sysfs_name(vendor: Vendor, device: &str, vram: u64) -> String {
    let device = device.trim();
    match (vendor, parse_vendor_id(device).and_then(intel_card_series)) {
        (Vendor::Intel, Some(series)) => format!("Intel Arc {series}-series ({device})"),
        (Vendor::Intel, None) if vram >= 3 << 30 => format!("Intel Arc A-series ({device})"),
        _ => format!("{} graphics ({device})", vendor.label()),
    }
}

/// Detected once; later calls return the cached answer.
pub fn detect() -> &'static GpuInfo {
    static INFO: OnceLock<GpuInfo> = OnceLock::new();
    INFO.get_or_init(|| GpuInfo::from_adapters(read_adapters()))
}

#[cfg(windows)]
fn read_adapters() -> Vec<Adapter> {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    const CLASS: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let Ok(class) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(CLASS) else {
        return Vec::new();
    };
    class
        .enum_keys()
        .flatten()
        .filter(|k| k.len() == 4 && k.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|k| {
            let key = class.open_subkey(k).ok()?;
            let name: String = key.get_value("DriverDesc").ok()?;
            let id: String = key.get_value("MatchingDeviceId").unwrap_or_default();
            let vram = key
                .get_value::<u64, _>("HardwareInformation.qwMemorySize")
                .or_else(|_| {
                    key.get_value::<u32, _>("HardwareInformation.MemorySize")
                        .map(u64::from)
                })
                .unwrap_or(0);
            Some(Adapter {
                name,
                vendor: parse_vendor_id(&id).map_or(Vendor::Unknown, Vendor::from_pci_id),
                vram,
                driver: key.get_value("DriverVersion").unwrap_or_default(),
            })
        })
        .collect()
}

#[cfg(not(windows))]
fn read_adapters() -> Vec<Adapter> {
    let Ok(cards) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    cards
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("card") && !n.contains('-')
        })
        .filter_map(|e| {
            let dev = e.path().join("device");
            let read = |f: &str| std::fs::read_to_string(dev.join(f)).ok();
            let vendor = Vendor::from_pci_id(parse_vendor_id(&read("vendor")?)?);
            let device = read("device").unwrap_or_default();
            let vram = read("mem_info_vram_total")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            Some(Adapter {
                name: sysfs_name(vendor, &device, vram),
                vendor,
                vram,
                driver: String::new(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(name: &str, vendor: Vendor, gb: u64) -> Adapter {
        Adapter {
            name: name.into(),
            vendor,
            vram: gb << 30,
            driver: String::new(),
        }
    }

    #[test]
    fn reads_vendor_ids() {
        assert_eq!(
            parse_vendor_id(r"PCI\VEN_10DE&DEV_2684&SUBSYS_88E21043"),
            Some(0x10de)
        );
        assert_eq!(parse_vendor_id("pci\\ven_1002&dev_744c"), Some(0x1002));
        assert_eq!(parse_vendor_id("0x8086\n"), Some(0x8086));
        assert_eq!(parse_vendor_id("ROOT\\BasicRender"), None);
        assert_eq!(parse_vendor_id(""), None);
        assert_eq!(Vendor::from_pci_id(0x1414), Vendor::Unknown);
    }

    #[test]
    fn tells_cards_from_built_in_graphics() {
        assert!(a("NVIDIA GeForce RTX 4070", Vendor::Nvidia, 12).is_discrete());
        assert!(a("AMD Radeon RX 7800 XT", Vendor::Amd, 16).is_discrete());
        assert!(!a("AMD Radeon(TM) Graphics", Vendor::Amd, 0).is_discrete());
        assert!(!a("AMD Radeon(TM) 780M", Vendor::Amd, 0).is_discrete());
        assert!(a("Intel(R) Arc(TM) A770 Graphics", Vendor::Intel, 16).is_discrete());
        assert!(a("Intel(R) Arc(TM) B580 Graphics", Vendor::Intel, 0).is_discrete());
        assert!(!a("Intel(R) Arc(TM) Graphics", Vendor::Intel, 0).is_discrete());
        assert!(!a("Intel(R) UHD Graphics 770", Vendor::Intel, 0).is_discrete());
    }

    #[test]
    fn an_intel_card_is_known_by_its_id_where_the_system_gives_no_name() {
        let card = |device: &str| Adapter {
            name: sysfs_name(Vendor::Intel, device, 0),
            vendor: Vendor::Intel,
            vram: 0,
            driver: String::new(),
        };
        assert_eq!(card("0x56a0\n").name, "Intel Arc A-series (0x56a0)");
        assert!(card("0x56a0\n").is_discrete(), "an A-series card");
        assert!(card("0xe20b").is_discrete(), "a B-series card");
        assert!(
            !card("0x4680").is_discrete(),
            "built into a desktop processor"
        );
        assert!(
            !card("0x7d55").is_discrete(),
            "built into a laptop processor"
        );
        assert!(!card("").is_discrete());
        assert_eq!(
            sysfs_name(Vendor::Amd, "0x744c", 16 << 30),
            "AMD graphics (0x744c)"
        );
    }

    #[test]
    fn a_laptop_with_two_adapters_uses_the_discrete_card() {
        let info = GpuInfo::from_adapters(vec![
            a("Microsoft Basic Render Driver", Vendor::Unknown, 0),
            a("Intel(R) Iris(R) Xe Graphics", Vendor::Intel, 1),
            a("NVIDIA GeForce RTX 3060 Laptop GPU", Vendor::Nvidia, 6),
        ]);
        assert_eq!(info.vendor(), Vendor::Nvidia);
        assert_eq!(info.adapters.len(), 2);
        assert_eq!(info.summary(), "NVIDIA GeForce RTX 3060 Laptop GPU (6 GB)");

        let amd = GpuInfo::from_adapters(vec![
            a("AMD Radeon(TM) Graphics", Vendor::Amd, 0),
            a("AMD Radeon RX 7600M XT", Vendor::Amd, 8),
        ]);
        assert_eq!(amd.primary().unwrap().name, "AMD Radeon RX 7600M XT");

        let arc = GpuInfo::from_adapters(vec![
            a("AMD Radeon(TM) Graphics", Vendor::Amd, 0),
            a("Intel(R) Arc(TM) A750 Graphics", Vendor::Intel, 8),
        ]);
        assert_eq!(
            arc.vendor(),
            Vendor::Intel,
            "an Arc card beside AMD built-in graphics gets the Arc build"
        );
    }

    #[test]
    fn no_adapter_means_unknown_and_every_build_is_shown() {
        let none = GpuInfo::from_adapters(vec![a(
            "Parsec Virtual Display Adapter",
            Vendor::Unknown,
            0,
        )]);
        assert_eq!(none.vendor(), Vendor::Unknown);
        assert_eq!(none.summary(), "No graphics card recognised");
        assert_eq!(Vendor::from_setting(" ARC "), Some(Vendor::Intel));
        assert_eq!(Vendor::from_setting(""), None);
    }

    #[test]
    fn detection_runs_on_this_machine_and_is_cached() {
        let first = detect() as *const GpuInfo;
        assert_eq!(first, detect() as *const GpuInfo);
    }
}
