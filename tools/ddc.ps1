<#
.SYNOPSIS
  Read and change external monitor settings over DDC/CI (Windows dxva2.dll).

.DESCRIPTION
  Works on monitors that have DDC/CI enabled in their own OSD menu.
  Internal laptop panels usually do not answer DDC/CI.
  Note: every DDC/CI read or write closes the monitor's own OSD menu if it is open.

.EXAMPLE
  .\tools\ddc.ps1 -List
  .\tools\ddc.ps1 -Get brightness
  .\tools\ddc.ps1 -Set brightness 40
  .\tools\ddc.ps1 -Set contrast 60 -Monitor DISPLAY5
  .\tools\ddc.ps1 -Set input hdmi1 -Monitor primary
  .\tools\ddc.ps1 -Get 0x14 -Monitor 1
  .\tools\ddc.ps1 -Capabilities

.PARAMETER Monitor
  all (default: every DDC/CI monitor), primary, external (non-primary),
  an index from -List (1, 2, ...), or a device name such as DISPLAY5.

.PARAMETER Get / Set
  Feature name or raw VCP code (0x10). Names:
  brightness, contrast, volume, mute, input, power, colorpreset,
  red, green, blue, sharpness.
  input values: dp1, dp2, hdmi1, hdmi2, usbc, vga, dvi (or a number).
  power values: on, standby, off (or a number; "off" may need the monitor's power button to wake).
#>
[CmdletBinding(DefaultParameterSetName = 'List')]
param(
    [Parameter(ParameterSetName = 'List')][switch]$List,
    [Parameter(ParameterSetName = 'Get', Mandatory)][string]$Get,
    [Parameter(ParameterSetName = 'Set', Mandatory, Position = 0)][string]$Set,
    [Parameter(ParameterSetName = 'Set', Mandatory, Position = 1)][string]$Value,
    [Parameter(ParameterSetName = 'Caps')][switch]$Capabilities,
    [string]$Monitor = 'all'
)

$ErrorActionPreference = 'Stop'

if (-not ('NmDdc' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public class NmDdcMonitor {
    public int Index; public string Device; public int Width; public int Height;
    public bool Primary; public string Description; public IntPtr Handle;
}

public static class NmDdc {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct PHYSICAL_MONITOR { public IntPtr h; [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string d; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct MONITORINFOEX { public int cb; public int l, t, r, b; public int wl, wt, wr, wb; public int f;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dev; }
    delegate bool EnumProc(IntPtr m, IntPtr dc, IntPtr r, IntPtr p);

    [DllImport("user32")] static extern bool EnumDisplayMonitors(IntPtr dc, IntPtr r, EnumProc cb, IntPtr p);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern bool GetMonitorInfoW(IntPtr m, ref MONITORINFOEX mi);
    [DllImport("dxva2")] static extern bool GetNumberOfPhysicalMonitorsFromHMONITOR(IntPtr m, out uint n);
    [DllImport("dxva2")] static extern bool GetPhysicalMonitorsFromHMONITOR(IntPtr m, uint n, [Out] PHYSICAL_MONITOR[] a);
    [DllImport("dxva2")] static extern bool DestroyPhysicalMonitor(IntPtr h);
    [DllImport("dxva2", SetLastError = true)] static extern bool GetVCPFeatureAndVCPFeatureReply(IntPtr h, byte code, IntPtr type, out uint cur, out uint max);
    [DllImport("dxva2", SetLastError = true)] static extern bool SetVCPFeature(IntPtr h, byte code, uint value);
    [DllImport("dxva2", SetLastError = true)] static extern bool GetCapabilitiesStringLength(IntPtr h, out uint len);
    [DllImport("dxva2", SetLastError = true)] static extern bool CapabilitiesRequestAndCapabilitiesReply(IntPtr h, StringBuilder s, uint len);

    public static List<NmDdcMonitor> Open() {
        var list = new List<NmDdcMonitor>();
        EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, (m, dc, r, p) => {
            var mi = new MONITORINFOEX(); mi.cb = Marshal.SizeOf(mi); GetMonitorInfoW(m, ref mi);
            uint n;
            if (GetNumberOfPhysicalMonitorsFromHMONITOR(m, out n) && n > 0) {
                var a = new PHYSICAL_MONITOR[n];
                if (GetPhysicalMonitorsFromHMONITOR(m, n, a)) {
                    foreach (var x in a) {
                        list.Add(new NmDdcMonitor {
                            Index = list.Count + 1, Device = mi.dev.Replace("\\\\.\\", ""),
                            Width = mi.r - mi.l, Height = mi.b - mi.t, Primary = (mi.f & 1) == 1,
                            Description = x.d, Handle = x.h });
                    }
                }
            }
            return true;
        }, IntPtr.Zero);
        return list;
    }

    public static void Close(List<NmDdcMonitor> list) { foreach (var m in list) DestroyPhysicalMonitor(m.Handle); }

    // Returns null when the monitor does not answer.
    public static uint[] Get(IntPtr h, byte code) {
        uint cur, max;
        for (int i = 0; i < 3; i++) {
            if (GetVCPFeatureAndVCPFeatureReply(h, code, IntPtr.Zero, out cur, out max)) return new uint[] { cur, max };
            System.Threading.Thread.Sleep(60);
        }
        return null;
    }

    public static bool Set(IntPtr h, byte code, uint value) {
        for (int i = 0; i < 3; i++) {
            if (SetVCPFeature(h, code, value)) return true;
            System.Threading.Thread.Sleep(60);
        }
        return false;
    }

    public static string Caps(IntPtr h) {
        uint len;
        if (!GetCapabilitiesStringLength(h, out len) || len == 0) return null;
        var sb = new StringBuilder((int)len);
        return CapabilitiesRequestAndCapabilitiesReply(h, sb, len) ? sb.ToString() : null;
    }
}
'@
}

$features = @{
    brightness = 0x10; contrast = 0x12; colorpreset = 0x14; red = 0x16; green = 0x18; blue = 0x1A
    input = 0x60; volume = 0x62; sharpness = 0x87; mute = 0x8D; power = 0xD6
}
$inputs = @{ vga = 0x01; dvi = 0x03; dp1 = 0x0F; dp2 = 0x10; hdmi1 = 0x11; hdmi2 = 0x12; usbc = 0x1B }
$powers = @{ on = 0x01; standby = 0x02; off = 0x05 }

function Resolve-Code([string]$name) {
    $k = $name.ToLowerInvariant()
    if ($features.ContainsKey($k)) { return [byte]$features[$k] }
    if ($k -match '^0x[0-9a-f]{1,2}$') { return [byte][Convert]::ToInt32($k, 16) }
    if ($k -match '^\d{1,3}$') { return [byte][int]$k }
    throw "Unknown feature '$name'. Use: $($features.Keys -join ', ') or a VCP code like 0x10."
}

function Resolve-Value([string]$feature, [string]$v) {
    $f = $feature.ToLowerInvariant(); $k = $v.ToLowerInvariant()
    if ($f -eq 'input' -and $inputs.ContainsKey($k)) { return [uint32]$inputs[$k] }
    if ($f -eq 'power' -and $powers.ContainsKey($k)) { return [uint32]$powers[$k] }
    if ($f -eq 'mute') { if ($k -eq 'on') { return [uint32]1 }; if ($k -eq 'off') { return [uint32]2 } }
    if ($k -match '^0x[0-9a-f]+$') { return [uint32][Convert]::ToInt32($k, 16) }
    if ($k -match '^\d+$') { return [uint32]$k }
    throw "Invalid value '$v' for '$feature'."
}

function Select-Monitors($all) {
    $m = $Monitor.ToLowerInvariant()
    switch -Regex ($m) {
        '^all$'      { return $all }
        '^primary$'  { return $all | Where-Object Primary }
        '^external$' { return $all | Where-Object { -not $_.Primary } }
        '^\d+$'      { return $all | Where-Object { $_.Index -eq [int]$m } }
        default      { return $all | Where-Object { $_.Device -ieq $Monitor -or $_.Device -ieq "DISPLAY$m" } }
    }
}

$all = [NmDdc]::Open()
try {
    $targets = @(Select-Monitors $all)
    if ($targets.Count -eq 0) { throw "No monitor matches '$Monitor'. Run -List to see them." }

    switch ($PSCmdlet.ParameterSetName) {
        'List' {
            foreach ($m in $targets) {
                $b = [NmDdc]::Get($m.Handle, 0x10); $c = [NmDdc]::Get($m.Handle, 0x12)
                [pscustomobject]@{
                    Index      = $m.Index
                    Device     = $m.Device
                    Resolution = "$($m.Width)x$($m.Height)"
                    Primary    = $m.Primary
                    DdcCi      = [bool]$b
                    Brightness = if ($b) { "$($b[0])/$($b[1])" } else { '-' }
                    Contrast   = if ($c) { "$($c[0])/$($c[1])" } else { '-' }
                }
            }
        }
        'Get' {
            $code = Resolve-Code $Get
            foreach ($m in $targets) {
                $r = [NmDdc]::Get($m.Handle, $code)
                [pscustomobject]@{
                    Index = $m.Index; Device = $m.Device; Feature = $Get; Code = ('0x{0:X2}' -f $code)
                    Current = if ($r) { $r[0] } else { $null }; Max = if ($r) { $r[1] } else { $null }
                    Ok = [bool]$r
                }
            }
        }
        'Set' {
            $code = Resolve-Code $Set
            $val = Resolve-Value $Set $Value
            foreach ($m in $targets) {
                $before = [NmDdc]::Get($m.Handle, $code)
                if (-not $before -and $Monitor -ieq 'all') { continue }  # skip non-DDC panels silently
                $ok = [NmDdc]::Set($m.Handle, $code, $val)
                [pscustomobject]@{
                    Index = $m.Index; Device = $m.Device; Feature = $Set; Code = ('0x{0:X2}' -f $code)
                    Before = if ($before) { $before[0] } else { $null }; Requested = $val; Ok = $ok
                }
            }
        }
        'Caps' {
            foreach ($m in $targets) {
                [pscustomobject]@{ Index = $m.Index; Device = $m.Device; Capabilities = [NmDdc]::Caps($m.Handle) }
            }
        }
    }
}
finally {
    [NmDdc]::Close($all)
}
