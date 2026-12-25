// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only Windows performance preflight signals for the system report and Home warning.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreflightInfo {
    pub vbs_enabled: Option<bool>,
    pub hvci_enabled: Option<bool>,
    pub power_saver_active: Option<bool>,
}

#[cfg(windows)]
pub(crate) fn read() -> PreflightInfo {
    windows::read()
}

#[cfg(not(windows))]
pub(crate) fn read() -> PreflightInfo {
    PreflightInfo::default()
}

fn resolve_vbs_state(
    hvci: Option<bool>,
    registry_vbs: Option<bool>,
    hypervisor_present: bool,
) -> Option<bool> {
    if hvci == Some(true) {
        Some(true)
    } else if !hypervisor_present {
        Some(false)
    } else {
        registry_vbs
    }
}

fn is_power_saver_guid(guid: u128) -> bool {
    const GUID_MAX_POWER_SAVINGS: u128 = 0xa1841308_3541_4fab_bc81_f71556f20b4a;
    guid == GUID_MAX_POWER_SAVINGS
}

#[cfg(windows)]
mod windows {
    use super::{PreflightInfo, is_power_saver_guid, resolve_vbs_state};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    const SYSTEM_CODE_INTEGRITY_INFORMATION: u32 = 103;
    const CODE_INTEGRITY_OPTION_HVCI_KMCI_ENABLED: u32 = 0x400;

    #[repr(C)]
    struct SystemCodeIntegrityInfo {
        length: u32,
        code_integrity_options: u32,
    }

    const _: () = {
        assert!(std::mem::size_of::<SystemCodeIntegrityInfo>() == 8);
        assert!(std::mem::offset_of!(SystemCodeIntegrityInfo, code_integrity_options) == 4);
    };

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const _: () = {
        assert!(std::mem::size_of::<Guid>() == 16);
        assert!(std::mem::offset_of!(Guid, data1) == 0);
        assert!(std::mem::offset_of!(Guid, data2) == 4);
        assert!(std::mem::offset_of!(Guid, data3) == 6);
        assert!(std::mem::offset_of!(Guid, data4) == 8);
    };

    #[link(name = "ntdll")]
    unsafe extern "system" {
        #[link_name = "NtQuerySystemInformation"]
        fn nt_query_system_information(
            system_information_class: u32,
            system_information: *mut c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    #[link(name = "PowrProf")]
    unsafe extern "system" {
        #[link_name = "PowerGetActiveScheme"]
        fn power_get_active_scheme(
            user_root_power_key: *mut c_void,
            active_policy_guid: *mut *mut Guid,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "LocalFree"]
        fn local_free(memory: *mut c_void) -> *mut c_void;
    }

    fn read_hklm_dword(hklm: &RegKey, subkey: &str, name: &str) -> Option<u32> {
        hklm.open_subkey(subkey)
            .ok()?
            .get_value::<u32, _>(name)
            .ok()
    }

    fn query_hvci_enabled(hklm: &RegKey) -> Option<bool> {
        let mut info = SystemCodeIntegrityInfo {
            length: std::mem::size_of::<SystemCodeIntegrityInfo>() as u32,
            code_integrity_options: 0,
        };

        // SAFETY: this is the documented 8-byte SYSTEM_CODEINTEGRITY_INFORMATION layout;
        // the length field is initialized and the API writes no more than that length.
        let status = unsafe {
            nt_query_system_information(
                SYSTEM_CODE_INTEGRITY_INFORMATION,
                (&mut info as *mut SystemCodeIntegrityInfo).cast(),
                info.length,
                null_mut(),
            )
        };
        if status >= 0 {
            return Some(
                info.code_integrity_options & CODE_INTEGRITY_OPTION_HVCI_KMCI_ENABLED != 0,
            );
        }

        read_hklm_dword(
            hklm,
            r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
            "Enabled",
        )
        .map(|value| value == 1)
    }

    #[cfg(target_arch = "x86_64")]
    fn hypervisor_present() -> bool {
        const CPUID_1_ECX_HYPERVISOR_PRESENT: u32 = 1 << 31;
        // SAFETY: CPUID leaf 1 is supported on x86_64.
        unsafe { core::arch::x86_64::__cpuid(1).ecx & CPUID_1_ECX_HYPERVISOR_PRESENT != 0 }
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn hypervisor_present() -> bool {
        true
    }

    fn query_vbs_enabled(hklm: &RegKey, hvci: Option<bool>) -> Option<bool> {
        let registry_vbs = read_hklm_dword(
            hklm,
            r"SYSTEM\CurrentControlSet\Control\DeviceGuard",
            "EnableVirtualizationBasedSecurity",
        )
        .map(|value| value == 1);

        resolve_vbs_state(hvci, registry_vbs, hypervisor_present())
    }

    fn guid_to_u128(guid: &Guid) -> u128 {
        ((guid.data1 as u128) << 96)
            | ((guid.data2 as u128) << 80)
            | ((guid.data3 as u128) << 64)
            | (u64::from_be_bytes(guid.data4) as u128)
    }

    fn query_power_saver_active() -> Option<bool> {
        struct ActiveScheme(*mut Guid);

        impl Drop for ActiveScheme {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: PowerGetActiveScheme allocates the GUID with LocalAlloc; this guard
                    // releases the returned pointer exactly once, including on early returns.
                    unsafe {
                        let _ = local_free(self.0.cast());
                    }
                }
            }
        }

        let mut scheme: *mut Guid = null_mut();
        // SAFETY: a null root key requests the current user's active scheme; the output pointer
        // is initialized and owned by ActiveScheme after the call.
        let status = unsafe { power_get_active_scheme(null_mut(), &mut scheme) };
        let _owned = ActiveScheme(scheme);
        if status != 0 || scheme.is_null() {
            return None;
        }

        // SAFETY: the call succeeded and returned a non-null GUID kept alive by the guard.
        Some(is_power_saver_guid(guid_to_u128(unsafe { &*scheme })))
    }

    pub(super) fn read() -> PreflightInfo {
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        let hvci_enabled = query_hvci_enabled(&hklm);
        let vbs_enabled = query_vbs_enabled(&hklm, hvci_enabled);
        let power_saver_active = query_power_saver_active();

        PreflightInfo {
            vbs_enabled,
            hvci_enabled,
            power_saver_active,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hvci_implies_vbs_even_if_registry_disagrees() {
        assert_eq!(
            resolve_vbs_state(Some(true), Some(false), false),
            Some(true)
        );
    }

    #[test]
    fn stale_vbs_registry_does_not_override_missing_hypervisor() {
        assert_eq!(
            resolve_vbs_state(Some(false), Some(true), false),
            Some(false)
        );
    }

    #[test]
    fn registry_vbs_is_used_when_hypervisor_is_present() {
        assert_eq!(resolve_vbs_state(Some(false), Some(true), true), Some(true));
        assert_eq!(
            resolve_vbs_state(Some(false), Some(false), true),
            Some(false)
        );
    }

    #[test]
    fn unknown_vbs_state_stays_unknown_when_registry_is_unavailable() {
        assert_eq!(resolve_vbs_state(None, None, true), None);
    }

    #[test]
    fn only_the_power_saver_plan_guid_is_flagged() {
        assert!(is_power_saver_guid(0xa1841308_3541_4fab_bc81_f71556f20b4a));
        assert!(!is_power_saver_guid(0x381b4222_f694_41f0_9685_ff5bb260df2e));
    }
}
