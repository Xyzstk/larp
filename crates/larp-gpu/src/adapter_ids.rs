//! Which card an adapter really is, where a DLL between larp and DXGI says otherwise.
//!
//! OptiScaler, loaded as `dxgi.dll` beside `larp.exe`, answers `IDXGIAdapter::GetDesc1`
//! with an NVIDIA card's name and PCI ids on other vendors' cards (its `Dxgi` spoofing), so
//! that games offer DLSS there. The device behind the adapter is still the card's own
//! driver: taken for NVIDIA's, an AMD or Intel card runs without every workaround its
//! driver needs, and with the forms made for NVIDIA's. Windows' graphics kernel is asked
//! for the ids instead, by the adapter's LUID.

use std::sync::{Mutex, Once};

use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERY_DEVICE_IDS,
    D3DKMT_QUERYADAPTERINFO, D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
    KMTQAITYPE_PHYSICALADAPTERDEVICEIDS,
};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_DESC1, IDXGIAdapter1};

/// A card's PCI vendor and device id.
type Ids = (u32, u32);

/// `IDXGIAdapter1::GetDesc1`, with the vendor, device and name of the card the adapter is
/// on where DXGI's answer is another vendor's ([`corrected`]). Under Wine DXGI's answer
/// stands: what DXVK hides there is told apart by the name (`larp_shader::emit::amd_adapter`).
pub(crate) fn desc(adapter: &IDXGIAdapter1) -> windows::core::Result<DXGI_ADAPTER_DESC1> {
    // SAFETY: a live adapter fills a descriptor of value fields.
    let told = unsafe { adapter.GetDesc1() }?;
    if crate::host::on_wine() {
        return Ok(told);
    }
    let desc = corrected(told, kernel_ids(told.AdapterLuid));
    if desc.VendorId != told.VendorId {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                told_vendor = format_args!("{:#06x}", told.VendorId),
                told_device = format_args!("{:#06x}", told.DeviceId),
                vendor = format_args!("{:#06x}", desc.VendorId),
                device = format_args!("{:#06x}", desc.DeviceId),
                "host adapter: DXGI names another vendor's card than the one Windows runs \
                 (OptiScaler's Dxgi spoofing does this): the card's own ids are used (said once)"
            );
        });
    }
    Ok(desc)
}

/// `told` with the card's own ids where `ids`, the kernel's, are of another vendor of cards.
/// The name goes with them: it is the hidden vendor's, and `amd_adapter` and the Blackwell
/// check read it. No answer changes nothing, nor does another vendor's (a virtual machine's
/// adapter, which stands for the card DXGI names).
fn corrected(told: DXGI_ADAPTER_DESC1, ids: Option<Ids>) -> DXGI_ADAPTER_DESC1 {
    let Some((vendor, device)) = ids.filter(|&(v, _)| v != told.VendorId) else {
        return told;
    };
    let name = match vendor {
        0x1002 => "AMD graphics card",
        0x8086 => "Intel graphics card",
        0x10de => "NVIDIA graphics card",
        _ => return told,
    };
    let mut desc = DXGI_ADAPTER_DESC1 {
        VendorId: vendor,
        DeviceId: device,
        Description: [0; 128],
        ..told
    };
    for (slot, unit) in desc.Description.iter_mut().zip(name.encode_utf16()) {
        *slot = unit;
    }
    desc
}

/// The ids Windows' graphics kernel has for the adapter `luid`, kept once asked for: `None`
/// where it does not say.
fn kernel_ids(luid: LUID) -> Option<Ids> {
    static ASKED: Mutex<Vec<((u32, i32), Option<Ids>)>> = Mutex::new(Vec::new());
    let key = (luid.LowPart, luid.HighPart);
    let asked = || ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let known = asked().iter().find(|(k, _)| *k == key).map(|&(_, ids)| ids);
    if let Some(ids) = known {
        return ids;
    }
    // With the list unlocked: these calls go to the driver. Two threads may both ask the
    // first time; remember() makes every caller use the first cached answer.
    let ids = ask_kernel(luid);
    let mut asked = asked();
    remember(&mut asked, key, ids)
}

/// Returns the first answer cached for this LUID, including a missing answer.
fn remember(
    asked: &mut Vec<((u32, i32), Option<Ids>)>,
    key: (u32, i32),
    ids: Option<Ids>,
) -> Option<Ids> {
    if let Some(&(_, known)) = asked.iter().find(|(k, _)| *k == key) {
        known
    } else {
        asked.push((key, ids));
        ids
    }
}

fn ask_kernel(luid: LUID) -> Option<Ids> {
    let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
    // SAFETY: the packet is ours; the call writes the handle.
    if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
        return None;
    }
    // Physical adapter 0: the one a device without linked nodes is on.
    let mut answer = D3DKMT_QUERY_DEVICE_IDS::default();
    let mut query = D3DKMT_QUERYADAPTERINFO {
        hAdapter: open.hAdapter,
        Type: KMTQAITYPE_PHYSICALADAPTERDEVICEIDS,
        pPrivateDriverData: (&raw mut answer).cast(),
        PrivateDriverDataSize: size_of::<D3DKMT_QUERY_DEVICE_IDS>() as u32,
    };
    // SAFETY: an open adapter, and a writable answer of the size given; both outlive the calls.
    let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
    // SAFETY: the handle opened above, closed once.
    let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: open.hAdapter }) };
    status.is_ok().then_some((answer.DeviceIds.VendorID, answer.DeviceIds.DeviceID))
}

#[cfg(test)]
mod tests {
    use super::{corrected, desc, kernel_ids, remember};
    use crate::host::desc_amd;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };

    fn told(vendor: u32, device: u32, name: &str) -> DXGI_ADAPTER_DESC1 {
        let mut desc = DXGI_ADAPTER_DESC1 {
            VendorId: vendor,
            DeviceId: device,
            DedicatedVideoMemory: 7,
            ..Default::default()
        };
        for (slot, unit) in desc.Description.iter_mut().zip(name.encode_utf16()) {
            *slot = unit;
        }
        desc
    }

    /// An AMD card that DXGI names an NVIDIA one gets AMD's workarounds, as it does unhidden.
    #[test]
    fn an_amd_card_named_nvidia_is_amd() {
        let hidden = told(0x10de, 0x1111, "NVIDIA graphics card");
        assert!(!desc_amd(&hidden), "DXGI's answer alone");
        let own = corrected(hidden, Some((0x1002, 0x2222)));
        assert!(desc_amd(&own));
        assert_eq!((own.VendorId, own.DeviceId, own.DedicatedVideoMemory), (0x1002, 0x2222, 7));
        let intel = corrected(hidden, Some((0x8086, 0x3333)));
        assert_eq!((intel.VendorId, intel.DeviceId), (0x8086, 0x3333));
        assert!(!String::from_utf16_lossy(&intel.Description).contains("NVIDIA"));
    }

    /// A card DXGI names rightly, or one the kernel does not answer for, keeps DXGI's answer.
    #[test]
    fn an_answer_that_agrees_or_is_missing_changes_nothing() {
        let card = told(0x10de, 0x1111, "NVIDIA graphics card");
        for ids in [None, Some((0, 0)), Some((0x1414, 0x8e)), Some((0x10de, 0x4444))] {
            assert_eq!(corrected(card, ids), card, "{ids:?}");
        }
    }

    /// Concurrent first queries must converge on the first cached answer, including None.
    #[test]
    fn racing_kernel_id_queries_use_the_first_cached_answer() {
        let key = (0x1234, -1);
        let mut asked = Vec::new();
        let first = Some((0x1002, 0x2222));
        assert_eq!(remember(&mut asked, key, first), first);
        assert_eq!(remember(&mut asked, key, Some((0x10de, 0x3333))), first);
        assert_eq!(asked, vec![(key, first)]);

        let missing = (0x5678, 1);
        assert_eq!(remember(&mut asked, missing, None), None);
        assert_eq!(remember(&mut asked, missing, Some((0x8086, 0x4444))), None);
        assert_eq!(asked.len(), 2);
    }

    /// The kernel answers for this PC's cards, and as DXGI does where nothing stands between.
    #[test]
    fn the_kernel_and_dxgi_agree_on_this_pc() {
        if crate::host::on_wine() {
            return;
        }
        // SAFETY: plain DXGI queries on live objects.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return };
        let mut index = 0;
        // SAFETY: indices in order on a live factory.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(index) } {
            index += 1;
            // SAFETY: a live adapter.
            let Ok(told) = (unsafe { adapter.GetDesc1() }) else { continue };
            if told.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            assert_eq!(kernel_ids(told.AdapterLuid), Some((told.VendorId, told.DeviceId)));
            assert_eq!(desc(&adapter).unwrap(), told);
        }
        eprintln!("adapters asked: {index}");
    }
}
