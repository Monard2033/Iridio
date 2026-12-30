//! Keeps the app off a laptop's discrete GPU.
//!
//! On a hybrid laptop the discrete GPU can be switched off when the charger is
//! unplugged (ASUS Eco mode and the like), and every app its driver lists as a
//! user is closed first. A taskbar must not be one of them. Two things put a
//! process on that list:
//!
//! 1. A Direct3D / Direct2D device made on the discrete GPU. That happens by
//!    default when the primary display is wired to it. Windows' per-app
//!    "Power saving" graphics preference moves those devices to the other GPU.
//! 2. Any accelerated presentation (hardware Direct2D target, swap chain,
//!    DirectComposition) on a display wired to the discrete GPU, even from a
//!    device on the integrated one. A child of the desktop window counts for
//!    every display, because that window spans them all. Only GDI and software
//!    Direct2D targets stay clear. So while such a display is connected, small
//!    windows are drawn on the CPU and the wallpaper is drawn by the integrated
//!    GPU into a texture and copied to its window with GDI.
//!
//! Desktop PCs (no battery) are left alone: nothing switches their GPU off.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory6, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_GPU_PREFERENCE_MINIMUM_POWER,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_SZ,
};

/// A PC with a battery: the only kind whose discrete GPU gets switched off.
fn has_battery() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let mut st = SYSTEM_POWER_STATUS::default();
        unsafe { GetSystemPowerStatus(&mut st) }.is_ok()
            && st.BatteryFlag != 255
            && (st.BatteryFlag & 128) == 0
    })
}

/// Sets Windows' per-app graphics preference for this exe to "Power saving"
/// (the same value as Settings > Display > Graphics), unless one is already
/// stored. Direct3D and Direct2D devices made on the default adapter then land
/// on the integrated GPU. Call it before any such device exists.
pub fn prefer_power_saving_gpu() {
    if !has_battery() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let name = super::to_wide(&exe.to_string_lossy());
    let data = super::to_wide("GpuPreference=1;");
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\DirectX\UserGpuPreferences"),
            &mut key,
        )
        .is_err()
        {
            return;
        }
        // A value the user picked in Settings is left alone.
        let stored = RegQueryValueExW(key, PCWSTR(name.as_ptr()), None, None, None, None).is_ok();
        if !stored {
            let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            let _ = RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes));
        }
        let _ = RegCloseKey(key);
    }
}

/// On a laptop, the hardware adapter Windows ranks first for low power use
/// (the integrated GPU). `None` on a desktop or if DXGI cannot say: use the
/// default adapter then.
pub fn power_saving_adapter() -> Option<IDXGIAdapter> {
    if !has_battery() {
        return None;
    }
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1().ok()?;
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
            .ok()?;
        let desc = adapter.GetDesc1().ok()?;
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            return None;
        }
        adapter.cast().ok()
    }
}

/// A Direct3D 11 device for drawing: on the integrated GPU of a laptop, on the
/// default hardware adapter elsewhere. `None` without a hardware GPU (a
/// software device would burn the CPU).
pub fn create_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let mut device = None;
        let mut ctx = None;
        let made = power_saving_adapter().is_some_and(|adapter| {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .is_ok()
        });
        if !made {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .ok()?;
        }
        Some((device?, ctx?))
    }
}

/// PCI vendor and device id of the power-saving GPU, as `VEN_xxxx&DEV_xxxx`.
fn saving_gpu_id() -> Option<String> {
    static CACHE: Mutex<Option<String>> = Mutex::new(None);
    let mut slot = CACHE.lock().ok()?;
    if slot.is_none() {
        let adapter: IDXGIAdapter1 = power_saving_adapter()?.cast().ok()?;
        let d = unsafe { adapter.GetDesc1() }.ok()?;
        *slot = Some(format!("VEN_{:04X}&DEV_{:04X}", d.VendorId, d.DeviceId));
    }
    slot.clone()
}

/// Ask Windows which GPU each active display is wired to. DXGI cannot be asked:
/// once the app has a GPU preference it lists every display under that GPU.
fn query_other_display() -> bool {
    let Some(saving) = saving_gpu_id() else {
        return false;
    };
    let mut i = 0;
    loop {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            return false;
        }
        i += 1;
        if dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        // "PCI\VEN_10DE&DEV_2C59&SUBSYS_..." for a real GPU; virtual and USB
        // display adapters have no PCI ids and are composed on the CPU anyway.
        let id = super::from_wide_null(&dd.DeviceID).to_ascii_uppercase();
        if id.contains("VEN_") && !id.contains(&saving) {
            return true;
        }
    }
}

/// `query_other_display`, asked at most once a second.
fn other_display_now() -> bool {
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    if !has_battery() {
        return false;
    }
    let Ok(mut slot) = CACHE.lock() else {
        return false;
    };
    match *slot {
        Some((at, value)) if at.elapsed() < Duration::from_secs(1) => value,
        _ => {
            let value = query_other_display();
            *slot = Some((Instant::now(), value));
            value
        }
    }
}

/// Diagnostics: `IRIDIO_PRESENT=software` or `=hardware` overrides the choice
/// (to compare cost, or to rule the policy out).
fn forced() -> Option<bool> {
    static CACHE: OnceLock<Option<bool>> = OnceLock::new();
    *CACHE.get_or_init(|| match std::env::var("IRIDIO_PRESENT").ok().as_deref() {
        Some("software") => Some(true),
        Some("hardware") => Some(false),
        _ => None,
    })
}

/// True when a display is wired to the discrete GPU of a laptop: no window may
/// then be presented with acceleration (see the module notes).
pub fn any_display_on_other_gpu() -> bool {
    if let Some(f) = forced() {
        return f;
    }
    other_display_now()
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "reads this PC's adapters"]
    fn topology_live() {
        use windows::core::Interface;
        use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
        match super::power_saving_adapter() {
            Some(adapter) => {
                let desc = unsafe { adapter.cast::<IDXGIAdapter1>().unwrap().GetDesc1().unwrap() };
                let name = String::from_utf16_lossy(&desc.Description);
                println!("power-saving adapter: {}", name.trim_end_matches('\0'));
            }
            None => println!("power-saving adapter: none (desktop PC or unknown)"),
        }
        println!("power-saving GPU id: {:?}", super::saving_gpu_id());
        println!("accelerated presentation off: {}", super::any_display_on_other_gpu());
    }
}
