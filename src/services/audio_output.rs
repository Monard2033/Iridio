//! Sound outputs: list them, switch the default one, and connect /
//! disconnect Bluetooth audio devices through their audio endpoint.
//!
//! Everything here is synchronous COM and is meant for a thread that already
//! initialized COM (the UI thread or a service worker).

use std::ffi::c_void;

use windows::core::{Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole, IConnector,
    IDeviceTopology, IMMDevice, IMMDeviceEnumerator, IPart, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0, KSPROPERTY_TYPE_GET,
    KSPROPSETID_BtAudio,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

/// PKEY_Device_FriendlyName ("Headphones (Galaxy Buds4 Pro)").
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

/// Undocumented but long-stable PolicyConfig COM class used by Windows' own
/// sound flyout to change the default endpoint.
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
/// IUnknown (3) + 10 methods before SetDefaultEndpoint.
const VTBL_SET_DEFAULT_ENDPOINT: usize = 13;

/// KSPROPERTY_ONESHOT_RECONNECT / KSPROPERTY_ONESHOT_DISCONNECT of KSPROPSETID_BtAudio.
const KS_ONESHOT_RECONNECT: u32 = 0;
const KS_ONESHOT_DISCONNECT: u32 = 1;

#[derive(Debug, Clone)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// Connected right now (false: paired / known but unplugged).
    pub active: bool,
}

fn enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

unsafe fn device_id(dev: &IMMDevice) -> Option<String> {
    let p: PWSTR = dev.GetId().ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s
}

unsafe fn device_name(dev: &IMMDevice) -> Option<String> {
    let store = dev.OpenPropertyStore(STGM_READ).ok()?;
    let v = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
    let p = PropVariantToStringAlloc(&v).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s.filter(|s| !s.trim().is_empty())
}

/// Active sound outputs, the default one marked.
pub fn list_outputs() -> Vec<OutputDevice> {
    let Some(en) = enumerator() else {
        return Vec::new();
    };
    unsafe {
        let default_id = en
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|d| device_id(&d));
        let Ok(coll) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let n = coll.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let Ok(dev) = coll.Item(i) else { continue };
            let (Some(id), Some(name)) = (device_id(&dev), device_name(&dev)) else {
                continue;
            };
            out.push(OutputDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                id,
                name,
                active: true,
            });
        }
        out
    }
}

/// Sound outputs including unplugged ones (connected first).
pub fn list_outputs_all() -> Vec<OutputDevice> {
    let Some(en) = enumerator() else {
        return Vec::new();
    };
    unsafe {
        let default_id = en
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|d| device_id(&d));
        let mask = windows::Win32::Media::Audio::DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0);
        let Ok(coll) = en.EnumAudioEndpoints(eRender, mask) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..coll.GetCount().unwrap_or(0) {
            let Ok(dev) = coll.Item(i) else { continue };
            let (Some(id), Some(name)) = (device_id(&dev), device_name(&dev)) else {
                continue;
            };
            let active = dev.GetState().map(|s| s == DEVICE_STATE_ACTIVE).unwrap_or(false);
            out.push(OutputDevice {
                is_default: active && default_id.as_deref() == Some(id.as_str()),
                id,
                name,
                active,
            });
        }
        out.sort_by_key(|o| !o.active);
        out
    }
}

/// Friendly name of the current default output.
pub fn default_output_name() -> Option<String> {
    let en = enumerator()?;
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        device_name(&dev)
    }
}

/// Make `id` the default output for every role (console, multimedia, calls).
pub fn set_default_output(id: &str) -> bool {
    unsafe {
        let Ok(unk) = CoCreateInstance::<_, windows::core::IUnknown>(
            &CLSID_POLICY_CONFIG_CLIENT,
            None,
            CLSCTX_ALL,
        ) else {
            return false;
        };
        let mut p: *mut c_void = std::ptr::null_mut();
        if unk.query(&IID_IPOLICY_CONFIG, &mut p).is_err() || p.is_null() {
            return false;
        }
        type SetDefault = unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT;
        type Release = unsafe extern "system" fn(*mut c_void) -> u32;
        let vtbl = *(p as *const *const usize);
        let set: SetDefault = std::mem::transmute(*vtbl.add(VTBL_SET_DEFAULT_ENDPOINT));
        let release: Release = std::mem::transmute(*vtbl.add(2));
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ok = true;
        for role in [eConsole, eMultimedia, eCommunications] {
            ok &= set(p, PCWSTR(wide.as_ptr()), role).is_ok();
        }
        release(p);
        ok
    }
}

/// Short label for an output: "Speakers (Realtek(R) Audio)" → "Speakers",
/// "Headphones (Galaxy Buds4 Pro)" → "Galaxy Buds4 Pro".
pub fn short_output_label(name: &str) -> String {
    let generic = ["speakers", "headphones", "headset", "earphones", "speaker"];
    if let (Some(open), true) = (name.find('('), name.ends_with(')')) {
        let head = name[..open].trim();
        let inner = name[open + 1..name.len() - 1].trim();
        if generic.contains(&head.to_ascii_lowercase().as_str())
            && !inner.to_ascii_lowercase().contains("realtek")
            && !inner.to_ascii_lowercase().contains("high definition")
            && !inner.is_empty()
        {
            return inner.to_string();
        }
        if !head.is_empty() {
            return head.to_string();
        }
    }
    name.trim().to_string()
}

/// Every Bluetooth-capable endpoint name (lower-case) with whether it is
/// active right now (true) or unplugged (false). One enumeration per call.
pub fn endpoint_states() -> Vec<(String, bool)> {
    let Some(en) = enumerator() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    unsafe {
        for flow in [eRender, eCapture] {
            for (dev, name) in endpoints(&en, flow) {
                let active = dev.GetState().map(|s| s == DEVICE_STATE_ACTIVE).unwrap_or(false);
                out.push((name.to_ascii_lowercase(), active));
            }
        }
    }
    out
}

/// Audio state of the Bluetooth device `device_name` from its endpoints:
/// Some(true) when any is active (audio connected), Some(false) when they are
/// all unplugged, None when it has no audio endpoint.
pub fn audio_connected(states: &[(String, bool)], device_name: &str) -> Option<bool> {
    let target = device_name.to_ascii_lowercase();
    let mut found = None;
    for (name, active) in states {
        if name.contains(&target) {
            found = Some(found.unwrap_or(false) || *active);
        }
    }
    found
}

unsafe fn endpoints(en: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<(IMMDevice, String)> {
    let mut out = Vec::new();
    let mask = windows::Win32::Media::Audio::DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0);
    let Ok(coll) = en.EnumAudioEndpoints(flow, mask) else {
        return out;
    };
    for i in 0..coll.GetCount().unwrap_or(0) {
        if let Ok(dev) = coll.Item(i) {
            if let Some(name) = device_name(&dev) {
                out.push((dev, name));
            }
        }
    }
    out
}

/// Ask the Bluetooth audio driver to connect (or disconnect) the device whose
/// endpoints carry `device_name`. Same mechanism as Windows' own "Connect"
/// button. Returns true if at least one endpoint accepted the request.
pub fn bt_audio_connect(device_name: &str, connect: bool) -> bool {
    let target = device_name.to_ascii_lowercase();
    let Some(en) = enumerator() else {
        return false;
    };
    let mut any = false;
    unsafe {
        for flow in [eRender, eCapture] {
            for (dev, name) in endpoints(&en, flow) {
                if !name.to_ascii_lowercase().contains(&target) {
                    continue;
                }
                if ks_oneshot(&dev, connect) {
                    any = true;
                }
            }
        }
    }
    any
}

/// The KS filter on the far side of an endpoint's connector, as IKsControl:
/// connector → IPart → its device topology → that device (an IMMDevice for the
/// Bluetooth audio filter) → IKsControl.
unsafe fn ks_control_for(other: &IConnector) -> Option<IKsControl> {
    let part = other.cast::<IPart>().ok()?;
    let topo = part.GetTopologyObject().ok()?;
    let id = topo.GetDeviceId().ok()?;
    let id_s = id.to_string().ok();
    CoTaskMemFree(Some(id.0 as *const c_void));
    let en = enumerator()?;
    let filter = en.GetDevice(&windows::core::HSTRING::from(id_s?)).ok()?;
    filter.Activate::<IKsControl>(CLSCTX_ALL, None).ok()
}

unsafe fn ks_oneshot(dev: &IMMDevice, connect: bool) -> bool {
    let Ok(topo) = dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None) else {
        return false;
    };
    let Ok(conn) = topo.GetConnector(0) else {
        return false;
    };
    let Ok(other): windows::core::Result<IConnector> = conn.GetConnectedTo() else {
        return false;
    };
    let Some(ks) = ks_control_for(&other) else {
        return false;
    };
    let prop = KSIDENTIFIER {
        Anonymous: KSIDENTIFIER_0 {
            Anonymous: KSIDENTIFIER_0_0 {
                Set: KSPROPSETID_BtAudio,
                Id: if connect {
                    KS_ONESHOT_RECONNECT
                } else {
                    KS_ONESHOT_DISCONNECT
                },
                Flags: KSPROPERTY_TYPE_GET,
            },
        },
    };
    let mut returned = 0u32;
    ks.KsProperty(
        &prop,
        std::mem::size_of::<KSIDENTIFIER>() as u32,
        std::ptr::null_mut(),
        0,
        &mut returned,
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends a real disconnect, waits, then a reconnect, printing every result.
    /// `cargo test bt_oneshot_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bt_oneshot_live() {
        let _com = crate::services::ComGuard::init_mta();
        let en = enumerator().expect("enumerator");
        for connect in [false, true] {
            unsafe {
                for (dev, name) in endpoints(&en, eRender) {
                    if !name.to_ascii_lowercase().contains("galaxy buds") {
                        continue;
                    }
                    let topo = dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None).unwrap();
                    let other = topo.GetConnector(0).unwrap().GetConnectedTo().unwrap();
                    let ks = ks_control_for(&other).expect("ks");
                    let prop = KSIDENTIFIER {
                        Anonymous: KSIDENTIFIER_0 {
                            Anonymous: KSIDENTIFIER_0_0 {
                                Set: KSPROPSETID_BtAudio,
                                Id: if connect { KS_ONESHOT_RECONNECT } else { KS_ONESHOT_DISCONNECT },
                                Flags: KSPROPERTY_TYPE_GET,
                            },
                        },
                    };
                    let mut ret = 0u32;
                    let r = ks.KsProperty(&prop, std::mem::size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut ret);
                    println!("{} {name}: {r:?} ret={ret}", if connect { "CONNECT" } else { "DISCONNECT" });
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(6));
            unsafe {
                for (dev, name) in endpoints(&en, eRender) {
                    if name.to_ascii_lowercase().contains("galaxy buds") {
                        println!("  after: {name} state={}", dev.GetState().map(|s| s.0).unwrap_or(0));
                    }
                }
            }
        }
    }

    /// Walks endpoint → topology → KS filter without sending anything.
    /// `cargo test bt_chain -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bt_chain_diagnose() {
        let _com = crate::services::ComGuard::init_mta();
        let en = enumerator().expect("enumerator");
        unsafe {
            for flow in [eRender, eCapture] {
                for (dev, name) in endpoints(&en, flow) {
                    let state = dev.GetState().map(|s| s.0).unwrap_or(0);
                    let topo = dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None);
                    let step = match topo {
                        Err(e) => format!("topology ERR {e:?}"),
                        Ok(topo) => match topo.GetConnector(0) {
                            Err(e) => format!("connector ERR {e:?}"),
                            Ok(conn) => match conn.GetConnectedTo() {
                                Err(e) => format!("connectedTo ERR {e:?}"),
                                Ok(other) => match ks_control_for(&other) {
                                    None => "IKsControl via filter device: none".to_string(),
                                    Some(_) => "KS OK via filter device".to_string(),
                                },
                            },
                        },
                    };
                    println!("{name} | state={state} | {step}");
                }
            }
        }
    }

    #[test]
    fn short_labels_for_outputs() {
        assert_eq!(short_output_label("Speakers (Realtek(R) Audio)"), "Speakers");
        assert_eq!(
            short_output_label("Headphones (Galaxy Buds4 Pro)"),
            "Galaxy Buds4 Pro"
        );
        assert_eq!(short_output_label("LG ULTRAGEAR (NVIDIA High Definition Audio)"), "LG ULTRAGEAR");
        assert_eq!(short_output_label("Digital Output"), "Digital Output");
    }
}
