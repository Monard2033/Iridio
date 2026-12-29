//! Paired Bluetooth devices: name, kind, connection and battery, the radio
//! switch, and connect / disconnect for audio devices.
//!
//! Connection state comes from WinRT (`BluetoothDevice` / `BluetoothLEDevice`),
//! batteries from the PnP property Windows fills for devices that report one.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use windows::core::GUID;
use windows::Devices::Bluetooth::{
    BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice, BluetoothMajorClass,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, DIGCF_PRESENT, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::DEVPROPKEY;

use crate::services::{audio_output, should_quit, ComGuard};
use crate::state::{AppState, BtDevice, BtKind, NoticeKind};

/// GUID_DEVCLASS_BLUETOOTH
const GUID_DEVCLASS_BLUETOOTH: GUID = GUID::from_u128(0xe0cbf06c_cd8b_4647_bb8a_263b43f0f974);
/// DEVPKEY_Bluetooth_Battery ({104EA319-6EE2-4701-BD47-8DDBF425BBE5}, 2): a byte, 0–100.
const DEVPKEY_BT_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};

/// How often the connection state is read (a property read per device).
const POLL: Duration = Duration::from_secs(3);
/// How often the paired list and batteries are re-read.
const FULL_REFRESH: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub enum BtCommand {
    Connect(String),
    Disconnect(String),
    SetRadio(bool),
    /// Re-read everything now (the Bluetooth tab was opened).
    Refresh,
}

static QUEUE: OnceLock<Mutex<VecDeque<BtCommand>>> = OnceLock::new();
static WORKER: OnceLock<Mutex<Option<Thread>>> = OnceLock::new();

/// Queue a command for the Bluetooth worker and wake it.
pub fn request(cmd: BtCommand) {
    if let Ok(mut q) = QUEUE.get_or_init(|| Mutex::new(VecDeque::new())).lock() {
        q.push_back(cmd);
    }
    if let Some(Ok(w)) = WORKER.get().map(|m| m.lock()) {
        if let Some(t) = w.as_ref() {
            t.unpark();
        }
    }
}

fn drain() -> Vec<BtCommand> {
    QUEUE
        .get_or_init(|| Mutex::new(VecDeque::new()))
        .lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default()
}

pub fn spawn(state: AppState) {
    let _ = thread::Builder::new().name("nm-bluetooth".into()).spawn(move || {
        if let Ok(mut w) = WORKER.get_or_init(|| Mutex::new(None)).lock() {
            *w = Some(thread::current());
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_loop(state)));
    });
}

/// One WinRT handle for a paired device (classic or LE).
enum Handle {
    Classic(BluetoothDevice),
    Le(BluetoothLEDevice),
}

impl Handle {
    fn connected(&self) -> bool {
        let st = match self {
            Handle::Classic(d) => d.ConnectionStatus(),
            Handle::Le(d) => d.ConnectionStatus(),
        };
        st.map(|s| s == BluetoothConnectionStatus::Connected).unwrap_or(false)
    }
}

struct Paired {
    name: String,
    kind: BtKind,
    address: u64,
    handle: Handle,
}

fn run_loop(state: AppState) {
    let _com = ComGuard::init_mta();
    let mut paired: Vec<Paired> = Vec::new();
    let mut batteries: HashMap<u64, u8> = HashMap::new();
    let mut last_full = Instant::now() - FULL_REFRESH * 2;
    let mut last_poll = Instant::now() - POLL * 2;
    let mut prev_connected: Option<HashMap<String, bool>> = None;

    loop {
        if should_quit(&state) {
            break;
        }
        let mut force = false;
        for cmd in drain() {
            match cmd {
                BtCommand::Refresh => force = true,
                BtCommand::SetRadio(on) => {
                    set_radio(on);
                    force = true;
                }
                BtCommand::Connect(name) | BtCommand::Disconnect(name)
                    if name.is_empty() => {}
                BtCommand::Connect(name) => {
                    run_connect(&state, &name, true);
                    force = true;
                }
                BtCommand::Disconnect(name) => {
                    run_connect(&state, &name, false);
                    force = true;
                }
            }
        }

        let gaming = state
            .lock()
            .map(|s| s.all_islands_hidden_by_gaming)
            .unwrap_or(false);

        if force || last_full.elapsed() >= FULL_REFRESH {
            last_full = Instant::now();
            paired = read_paired();
            batteries = read_batteries();
            last_poll = Instant::now() - POLL * 2;
        }

        if force || (!gaming && last_poll.elapsed() >= POLL) {
            last_poll = Instant::now();
            let radio_on = read_radio();
            let devices = merge(&paired, &batteries);
            let now_connected: HashMap<String, bool> =
                devices.iter().map(|d| (d.name.clone(), d.connected)).collect();

            // A device that just connected: refresh its battery once.
            let newly: Vec<String> = match &prev_connected {
                Some(prev) => devices
                    .iter()
                    .filter(|d| d.connected && !prev.get(&d.name).copied().unwrap_or(false))
                    .map(|d| d.name.clone())
                    .collect(),
                None => Vec::new(),
            };
            let gone: Vec<String> = match &prev_connected {
                Some(prev) => devices
                    .iter()
                    .filter(|d| !d.connected && prev.get(&d.name).copied().unwrap_or(false))
                    .map(|d| d.name.clone())
                    .collect(),
                None => Vec::new(),
            };
            let devices = if newly.is_empty() {
                devices
            } else {
                // Windows fills the battery a moment after the link comes up.
                thread::sleep(Duration::from_millis(600));
                batteries = read_batteries();
                merge(&paired, &batteries)
            };

            if let Ok(mut s) = state.lock() {
                let bt = &mut s.bluetooth;
                let changed = bt.devices != devices || bt.radio_on != radio_on;
                bt.devices = devices.clone();
                bt.radio_on = radio_on;
                for name in &newly {
                    let d = devices.iter().find(|d| &d.name == name);
                    let sub = match d.and_then(|d| d.battery) {
                        Some(b) => format!("Connected · {b}%"),
                        None => "Connected".to_string(),
                    };
                    s.push_notice(name.clone(), sub, None, NoticeKind::Bluetooth);
                }
                for name in &gone {
                    s.push_notice(name.clone(), "Disconnected", None, NoticeKind::Bluetooth);
                }
                if changed || !newly.is_empty() || !gone.is_empty() {
                    s.dirty_island = true;
                }
            }
            prev_connected = Some(now_connected);
        }

        thread::park_timeout(Duration::from_millis(500));
    }
}

fn run_connect(state: &AppState, name: &str, connect: bool) {
    if let Ok(mut s) = state.lock() {
        s.bluetooth.busy = Some(name.to_string());
        s.dirty_island = true;
    }
    let ok = audio_output::bt_audio_connect(name, connect);
    if ok {
        // Wait (up to 8 s) until the audio endpoint actually flips.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            let st = audio_output::endpoint_states();
            if audio_output::audio_connected(&st, name) == Some(connect) {
                break;
            }
            thread::sleep(Duration::from_millis(300));
        }
    }
    if let Ok(mut s) = state.lock() {
        s.bluetooth.busy = None;
        if !ok {
            s.push_notice(
                name.to_string(),
                if connect {
                    "Could not connect — is it on and nearby?"
                } else {
                    "Could not disconnect"
                },
                None,
                NoticeKind::Warning,
            );
        }
        s.dirty_island = true;
    }
}

fn read_paired() -> Vec<Paired> {
    let mut out = Vec::new();
    let classic = BluetoothDevice::GetDeviceSelectorFromPairingState(true)
        .and_then(|sel| DeviceInformation::FindAllAsyncAqsFilter(&sel))
        .and_then(|op| op.get());
    if let Ok(list) = classic {
        for info in list {
            let Ok(id) = info.Id() else { continue };
            let Ok(dev) = BluetoothDevice::FromIdAsync(&id).and_then(|op| op.get()) else {
                continue;
            };
            let name = dev.Name().map(|n| n.to_string()).unwrap_or_default();
            if name.trim().is_empty() {
                continue;
            }
            let major = dev.ClassOfDevice().and_then(|c| c.MajorClass()).ok();
            out.push(Paired {
                kind: kind_from(&name, major, None),
                address: dev.BluetoothAddress().unwrap_or(0),
                name,
                handle: Handle::Classic(dev),
            });
        }
    }
    let le = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)
        .and_then(|sel| DeviceInformation::FindAllAsyncAqsFilter(&sel))
        .and_then(|op| op.get());
    if let Ok(list) = le {
        for info in list {
            let Ok(id) = info.Id() else { continue };
            let Ok(dev) = BluetoothLEDevice::FromIdAsync(&id).and_then(|op| op.get()) else {
                continue;
            };
            let name = dev.Name().map(|n| n.to_string()).unwrap_or_default();
            if name.trim().is_empty() {
                continue;
            }
            let appearance = dev.Appearance().and_then(|a| a.Category()).ok();
            out.push(Paired {
                kind: kind_from(&name, None, appearance),
                address: dev.BluetoothAddress().unwrap_or(0),
                name,
                handle: Handle::Le(dev),
            });
        }
    }
    out
}

/// Merge classic + LE entries of one physical device (they share a name).
fn merge(paired: &[Paired], batteries: &HashMap<u64, u8>) -> Vec<BtDevice> {
    // Audio devices: "connected" means their sound is connected. Buds keep a
    // Bluetooth LE link (battery, companion app) even with audio disconnected.
    let endpoint_states = audio_output::endpoint_states();
    let mut out: Vec<BtDevice> = Vec::new();
    for p in paired {
        let connected = p.handle.connected();
        let battery = batteries.get(&p.address).copied();
        if let Some(d) = out.iter_mut().find(|d| d.name.eq_ignore_ascii_case(&p.name)) {
            d.connected |= connected;
            d.battery = match (d.battery, battery) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if d.kind == BtKind::Other {
                d.kind = p.kind;
            }
        } else {
            out.push(BtDevice {
                name: p.name.clone(),
                kind: p.kind,
                connected,
                battery,
                audio: false,
            });
        }
    }
    for d in &mut out {
        if let Some(on) = audio_output::audio_connected(&endpoint_states, &d.name) {
            d.audio = true;
            d.connected = on;
        }
    }
    // Connected first, then by name.
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.cmp(&b.name)));
    out
}

pub fn kind_from(name: &str, major: Option<BluetoothMajorClass>, appearance: Option<u16>) -> BtKind {
    let n = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    if has(&["controller", "gamepad", "xbox", "dualsense", "dualshock", "joy-con", "8bitdo"]) {
        return BtKind::Controller;
    }
    if has(&["watch", "band", "fitbit", "garmin"]) {
        return BtKind::Watch;
    }
    if has(&["buds", "airpods", "headphone", "headset", "earbud", "wh-", "wf-", "beats", "jabra", "pods"]) {
        return BtKind::Headphones;
    }
    if has(&["speaker", "soundbar", "jbl", "boom", "sonos", "soundlink"]) {
        return BtKind::Speaker;
    }
    if has(&["keyboard", "keys"]) {
        return BtKind::Keyboard;
    }
    if has(&["mouse", "trackpad", "mx master", "trackball"]) {
        return BtKind::Mouse;
    }
    if let Some(m) = major {
        if m == BluetoothMajorClass::AudioVideo {
            return BtKind::Headphones;
        }
        if m == BluetoothMajorClass::Phone {
            return BtKind::Phone;
        }
        if m == BluetoothMajorClass::Computer {
            return BtKind::Computer;
        }
        if m == BluetoothMajorClass::Wearable {
            return BtKind::Watch;
        }
    }
    match appearance {
        Some(0x03) => BtKind::Watch,
        Some(0x0F) => BtKind::Controller,
        Some(0x25) | Some(0x29) => BtKind::Headphones,
        Some(0x01) => BtKind::Phone,
        Some(0x02) => BtKind::Computer,
        _ => BtKind::Other,
    }
}

/// Battery levels by Bluetooth address, from `BTHLE\DEV_<addr>` / `BTHENUM\DEV_<addr>` nodes.
fn read_batteries() -> HashMap<u64, u8> {
    let mut out = HashMap::new();
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_BLUETOOTH), None, None, DIGCF_PRESENT)
        else {
            return out;
        };
        let mut i = 0u32;
        loop {
            let mut info = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(set, i, &mut info).is_err() {
                break;
            }
            i += 1;
            let mut id_buf = [0u16; 512];
            if SetupDiGetDeviceInstanceIdW(set, &info, Some(&mut id_buf), None).is_err() {
                continue;
            }
            let len = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
            let inst = String::from_utf16_lossy(&id_buf[..len]).to_ascii_uppercase();
            let Some(addr) = address_from_instance(&inst) else {
                continue;
            };
            let mut ptype = Default::default();
            let mut buf = [0u8; 4];
            let mut need = 0u32;
            if SetupDiGetDevicePropertyW(
                set,
                &info,
                &DEVPKEY_BT_BATTERY,
                &mut ptype,
                Some(&mut buf),
                Some(&mut need),
                0,
            )
            .is_ok()
                && need >= 1
                && buf[0] <= 100
            {
                out.insert(addr, buf[0]);
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

/// `BTHLE\DEV_8CA3ECBDE5C4\7&...` → 0x8CA3ECBDE5C4.
pub fn address_from_instance(inst: &str) -> Option<u64> {
    let i = inst.find("DEV_")?;
    let hex: String = inst[i + 4..].chars().take(12).collect();
    if hex.len() == 12 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        u64::from_str_radix(&hex, 16).ok()
    } else {
        None
    }
}

fn bt_radio() -> Option<Radio> {
    let radios = Radio::GetRadiosAsync().and_then(|op| op.get()).ok()?;
    radios
        .into_iter()
        .find(|r| r.Kind().map(|k| k == RadioKind::Bluetooth).unwrap_or(false))
}

fn read_radio() -> Option<bool> {
    bt_radio().and_then(|r| r.State().ok()).map(|s| s == RadioState::On)
}

fn set_radio(on: bool) {
    let _ = Radio::RequestAccessAsync().and_then(|op| op.get());
    if let Some(r) = bt_radio() {
        let _ = r
            .SetStateAsync(if on { RadioState::On } else { RadioState::Off })
            .and_then(|op| op.get());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses_from_instance_ids() {
        assert_eq!(
            address_from_instance(r"BTHLE\DEV_8CA3ECBDE5C4\7&21716ED6&0&8CA3ECBDE5C4"),
            Some(0x8CA3ECBDE5C4)
        );
        assert_eq!(
            address_from_instance(r"BTHENUM\DEV_5CDC49B76295\7&ABC256E&0&BLUETOOTHDEVICE_5CDC49B76295"),
            Some(0x5CDC49B76295)
        );
        assert_eq!(address_from_instance(r"BTH\MS_BTHBRB\6&22401E05&0&1"), None);
    }

    /// Live check on a real PC: `cargo test bt_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bt_live_devices() {
        let _com = ComGuard::init_mta();
        let paired = read_paired();
        let bats = read_batteries();
        println!("radio: {:?}", read_radio());
        for d in merge(&paired, &bats) {
            println!("{d:?}");
        }
        for o in audio_output::list_outputs() {
            println!("output: {} default={}", o.name, o.is_default);
        }
    }

    /// Disconnects and reconnects the Buds, printing the merged state each time.
    /// `cargo test bt_audio_state_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bt_audio_state_live() {
        let _com = ComGuard::init_mta();
        let paired = read_paired();
        let bats = read_batteries();
        let show = |tag: &str| {
            for d in merge(&paired, &bats).iter().filter(|d| d.name.contains("Buds")) {
                println!("{tag}: connected={} battery={:?} audio={}", d.connected, d.battery, d.audio);
            }
        };
        show("before");
        println!("disconnect ok={}", audio_output::bt_audio_connect("Galaxy Buds4 Pro", false));
        thread::sleep(Duration::from_secs(5));
        show("after-disconnect");
        println!("connect ok={}", audio_output::bt_audio_connect("Galaxy Buds4 Pro", true));
        thread::sleep(Duration::from_secs(7));
        show("after-connect");
    }

    #[test]
    fn device_kinds_from_names() {
        assert_eq!(kind_from("Galaxy Buds4 Pro", None, Some(37)), BtKind::Headphones);
        assert_eq!(kind_from("Galaxy Watch8 (XTTJ)", None, Some(0)), BtKind::Watch);
        assert_eq!(kind_from("Xbox Wireless Controller", None, Some(15)), BtKind::Controller);
        assert_eq!(kind_from("Something", Some(BluetoothMajorClass::AudioVideo), None), BtKind::Headphones);
        assert_eq!(kind_from("Something", None, None), BtKind::Other);
    }
}

/// Open a Settings page / URI such as `ms-settings:bluetooth`.
pub fn open_uri(uri: &str) {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let target = HSTRING::from(uri);
    unsafe {
        let _ = ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}
