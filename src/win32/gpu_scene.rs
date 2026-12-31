//! Live-wallpaper scenes drawn by a pixel shader on the GPU (Direct3D 11).
//!
//! The scene is rendered at a low resolution into a texture, copied back
//! through a pair of staging textures (one frame of latency, so the CPU never
//! waits for the GPU) and handed to the caller as BGRA rows, which the
//! wallpaper window uploads into its Direct2D layer and stretches.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{s, Interface};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
    D3D11_VIEWPORT,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11SamplerState, ID3D11ShaderResourceView, D3D11_BIND_SHADER_RESOURCE, D3D11_COMPARISON_NEVER,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_SAMPLER_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE_ADDRESS_CLAMP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

/// Which shader to run (matches `Params::scene`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuScene {
    Silk = 0,
    Smoke = 1,
    Pour = 2,
    Nebula = 3,
}

/// Shader inputs; layout matches `cbuffer P` in [`SHADER`] (16-byte rows).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Params {
    pub time: f32,
    pub width: f32,
    pub height: f32,
    pub scene: f32,
    /// Darkest tone, base, two accents and a highlight, RGB + unused.
    pub colors: [[f32; 4]; 5],
    pub light: f32,
    pub _pad: [f32; 3],
}

/// Every motion in the scenes is a closed loop of this many seconds, so the
/// wallpaper thread can wrap its clock: the picture never drifts away and
/// `float` time keeps its precision however long the PC stays on.
pub const LOOP_SECONDS: f64 = 7200.0;

const SHADER: &str = r#"
cbuffer P : register(b0) {
    float time; float width; float height; float scene;
    float4 c_dark; float4 c_base; float4 c_a; float4 c_b; float4 c_hi;
    float light; float3 pad;
};

float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
}

float hash(float2 p) {
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}
float noise(float2 p) {
    float2 i = floor(p), f = frac(p);
    float2 u = f * f * (3.0 - 2.0 * f);
    return lerp(lerp(hash(i), hash(i + float2(1, 0)), u.x),
                lerp(hash(i + float2(0, 1)), hash(i + float2(1, 1)), u.x), u.y);
}
// Angular step of one turn per loop (2*pi / 7200 s). Motion is built from
// whole numbers of turns, so every scene repeats exactly when time wraps.
static const float LOOP_W = 0.00087266463;
// A point going round a circle `n` times per loop (negative: the other way).
float2 orb(float t, float n, float ph) {
    float a = t * LOOP_W * n + ph;
    return float2(cos(a), sin(a));
}
float fbm(float2 p, int oct) {
    float v = 0.0, a = 0.5;
    const float2x2 m = float2x2(1.6, 1.2, -1.2, 1.6);
    [unroll(6)] for (int i = 0; i < oct; i++) { v += a * noise(p); p = mul(m, p); a *= 0.5; }
    return v;
}

// Liquid silk: broad diagonal folds with a glossy highlight along each crest.
float silk_h(float2 p, float t) {
    float w = 1.6 * fbm(p * 0.32 + 3.5 * orb(t, 7.0, 0.0), 4)
            + 0.7 * fbm(p * 0.65 + 4.4 * orb(t, -5.0, 1.9) + 3.7, 3);
    float d = dot(p, float2(0.78, 0.62));
    float s = sin(d * 4.6 + w * 5.0 + t * LOOP_W * 69.0);
    return s * 0.5 + 0.5;
}
float3 silk(float2 p, float t) {
    float e = 0.01;
    float h = silk_h(p, t);
    float hx = silk_h(p + float2(e, 0), t) - h;
    float hy = silk_h(p + float2(0, e), t) - h;
    // Shading from the slope of the folds is what makes it read as fabric.
    float3 n = normalize(float3(-hx / e * 0.55, -hy / e * 0.55, 1.0));
    float3 l = normalize(float3(-0.55, 0.5, 0.67));
    float lam = saturate(dot(n, l));
    float3 hv = normalize(l + float3(0, 0, 1));
    float spec = pow(saturate(dot(n, hv)), 32.0);
    float3 cloth = lerp(c_base.rgb, c_a.rgb, smoothstep(0.2, 1.0, h) * 0.6);
    float3 col = lerp(c_dark.rgb, cloth, 0.25 + 0.75 * pow(lam, 1.3));
    col += c_hi.rgb * spec * 0.7;
    return col;
}

// Smoke: turbulent, domain-warped noise with bright rims between currents.
float3 smoke(float2 p, float t) {
    float2 q = float2(fbm(p + 5.1 * orb(t, 9.0, 0.0), 4),
                      fbm(p + float2(5.2, 1.3) + 6.9 * orb(t, -7.0, 2.3), 4));
    float2 r = float2(fbm(p + 3.5 * q + float2(1.7, 9.2) + 3.6 * orb(t, 11.0, 4.1), 4),
                      fbm(p + 3.5 * q + float2(8.3, 2.8) + 2.5 * orb(t, -13.0, 0.7), 4));
    float f = fbm(p + 3.0 * r, 4);
    float3 col = lerp(c_dark.rgb, c_base.rgb, smoothstep(0.25, 0.75, f));
    col = lerp(col, c_a.rgb, smoothstep(0.55, 0.95, length(q) * f));
    // At least ~1.5 pixels wide whatever the resolution, so the rim never stair-steps.
    float rw = max(0.035, fwidth(f) * 1.5);
    float rim = (1.0 - smoothstep(0.0, rw, abs(f - 0.62))) * (0.035 / rw);
    col += c_hi.rgb * rim * 0.55;
    return col;
}

// Acrylic pour: marbled bands of the palette with thin pale lacing.
float3 pour(float2 p, float t) {
    float2 q = float2(fbm(p * 0.8 + 4.0 * orb(t, 8.0, 0.0), 4),
                      fbm(p * 0.8 + float2(3.1, 7.4) + 4.9 * orb(t, -6.0, 2.6), 4));
    float f = fbm(p * 0.6 + 2.8 * q, 4) * 3.2 + p.y * 0.18;
    float band = frac(f);
    int k = (int)abs(floor(f)) % 4;
    float3 a = k == 0 ? c_dark.rgb : (k == 1 ? c_base.rgb : (k == 2 ? c_a.rgb : c_b.rgb));
    float3 b = k == 0 ? c_base.rgb : (k == 1 ? c_a.rgb : (k == 2 ? c_b.rgb : c_dark.rgb));
    float3 col = lerp(a, b, smoothstep(0.82, 1.0, band));
    float lw = max(0.03, fwidth(f) * 1.5);
    float lace = (1.0 - smoothstep(0.0, lw, abs(band - 0.9))) * (0.03 / lw);
    col = lerp(col, c_hi.rgb, lace * 0.75);
    return col;
}

// Nebula: warped glowing gas in two hues, bright filaments, a hot core and dark dust lanes.
// Stars are drawn on top at full resolution by the wallpaper window.
float3 nebula(float2 p, float t) {
    // The cloud turns slowly about the middle of the screen while its gas keeps
    // churning. It used to slide sideways for ever, and after a while the
    // whole nebula had left the screen.
    float2 ctr = float2(width / height, 1.0) * 0.75;
    float2 d = p - ctr;
    float2 rot = orb(t, 3.0, 0.0);
    p = ctr + float2(d.x * rot.x - d.y * rot.y, d.x * rot.y + d.y * rot.x) + 0.10 * orb(t, 5.0, 1.3);
    float2 q = float2(fbm(p * 0.9, 4), fbm(p * 0.9 + float2(5.2, 1.3), 4));
    float2 r = float2(fbm(p * 0.9 + 3.0 * q + float2(1.7, 9.2) + 1.6 * orb(t, 10.0, 0.0), 4),
                      fbm(p * 0.9 + 3.0 * q + float2(8.3, 2.8) + 1.6 * orb(t, -8.0, 2.1), 4));
    float dens = fbm(p * 1.4 + 2.6 * r, 6);
    // Where the cloud is: about half the sky stays dark for the stars. The
    // gas is held a little towards the middle so there is always a nebula in view.
    float hold = 1.0 - smoothstep(0.30, 1.30, length(d) / 0.75);
    float mask = smoothstep(0.36, 0.60,
        fbm(p * 0.30 + float2(3.1, -1.7) + q * 0.35, 4) + 0.14 * hold - 0.04);
    float warm = smoothstep(0.40, 0.56, fbm(p * 0.42 + r * 0.7 + 11.0, 3));
    float haze = smoothstep(0.28, 0.62, dens) * mask;
    float glow = pow(smoothstep(0.44, 0.76, dens), 1.5) * mask;
    float3 col = c_dark.rgb;
    col += c_a.rgb * haze * (1.0 - warm) * 0.85;
    col += c_a.rgb * glow * (1.0 - warm) * 1.5;
    col += c_b.rgb * haze * warm * 0.55;
    col += c_b.rgb * glow * warm * 2.2;
    // Wispy bright filaments along the gas edges.
    float rid = 1.0 - abs(2.0 * fbm(p * 3.4 + r * 1.8, 4) - 1.0);
    float3 gcol = lerp(c_a.rgb, c_b.rgb, warm);
    col += lerp(gcol, c_hi.rgb, 0.3) * pow(rid, 8.0) * (haze * 0.6 + glow) * 0.9;
    // A hot, nearly white core where the gas is densest.
    float core = pow(saturate(glow * 1.15), 3.0);
    col += lerp(gcol, c_hi.rgb, 0.75) * core * 1.6;
    // Dark dust lanes cutting through the gas.
    float dn = fbm(p * 2.0 + q * 2.4 + 7.3, 5);
    float dust = smoothstep(0.54, 0.64, dn) * smoothstep(0.02, 0.30, haze + glow);
    col *= 1.0 - 0.92 * dust;
    // Faint galactic haze so the empty sky is not flat black.
    col += lerp(c_a.rgb, c_b.rgb, 0.5) * 0.035 * smoothstep(0.3, 0.8, fbm(p * 0.6 + 21.0, 3));
    return 1.0 - exp(-col * 1.6);
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    float2 uv = pos.xy / height;
    float t = time;
    float3 col = scene < 0.5 ? silk(uv * 2.4, t)
               : scene < 1.5 ? smoke(uv * 2.2, t)
               : scene < 2.5 ? pour(uv * 1.6, t)
               : nebula(uv * 1.5, t);
    // Soft vignette keeps the icons readable.
    float2 c = pos.xy / float2(width, height) - 0.5;
    float v = 1.0 - dot(c, c) * (light > 0.5 ? 0.35 : 0.9);
    col *= v;
    return float4(saturate(col), 1.0);
}
"#;

/// Full-screen pass for a displayed frame: blend the two key frames and add the stars.
const COMPOSITE: &str = r#"
Texture2D k0 : register(t0);
Texture2D k1 : register(t1);
Texture2D st : register(t2);
SamplerState sm : register(s0);
cbuffer C : register(b0) { float blend; float ctime; float stars_on; float width; float height; float3 pad; };

float4 ps_comp(float4 pos : SV_Position) : SV_Target {
    float2 uv = pos.xy / float2(width, height);
    float3 col = lerp(k0.Sample(sm, uv).rgb, k1.Sample(sm, uv).rgb, blend);
    if (stars_on > 0.5) {
        float4 s = st.Load(int3(pos.xy, 0));
        // Alpha holds each star's twinkle phase.
        float tw = 0.78 + 0.22 * sin(ctime * (0.5 + 1.5 * frac(s.a * 7.13)) + s.a * 6.283);
        col += s.rgb * tw;
    }
    return float4(saturate(col), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct CompParams {
    blend: f32,
    time: f32,
    stars_on: f32,
    width: f32,
    height: f32,
    _pad: [f32; 3],
}

struct KeyTex {
    tex: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
}

/// Where a finished frame goes.
enum Output {
    /// A flip-model swap chain on the window.
    Swap { swap: IDXGISwapChain1, back: Option<ID3D11RenderTargetView> },
    /// No swap chain (the window is on a display of another GPU, see
    /// `gpu_pref`): the frame is drawn into `tex` and copied to the window.
    Copied { hwnd: HWND, tex: ID3D11Texture2D, rtv: ID3D11RenderTargetView, staging: ID3D11Texture2D },
}

/// One monitor's wallpaper drawn straight by Direct3D: an output plus two
/// low-resolution key frames that never leave the GPU.
pub struct GpuSurface {
    out: Output,
    w: u32,
    h: u32,
    key_w: u32,
    key_h: u32,
    keys: [KeyTex; 2],
    stars: Option<ID3D11ShaderResourceView>,
}

impl GpuSurface {
    pub fn key_size(&self) -> (u32, u32) {
        (self.key_w, self.key_h)
    }
    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }
    pub fn has_stars(&self) -> bool {
        self.stars.is_some()
    }
}

pub struct GpuRenderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    ps_comp: ID3D11PixelShader,
    comp_cbuf: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    cbuf: ID3D11Buffer,
    /// One per display size (several monitors can differ).
    targets: Vec<Target>,
}

struct Target {
    w: u32,
    h: u32,
    tex: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    staging: [ID3D11Texture2D; 2],
    frame: usize,
    filled: [bool; 2],
}

fn compile(entry: windows::core::PCSTR, target: windows::core::PCSTR) -> windows::core::Result<Vec<u8>> {
    compile_src(SHADER, entry, target)
}

fn compile_src(src: &str, entry: windows::core::PCSTR, target: windows::core::PCSTR) -> windows::core::Result<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    unsafe {
        let r = D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            s!("live_wallpaper.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(e) = r {
            if let Some(err) = errors {
                let msg = std::slice::from_raw_parts(err.GetBufferPointer() as *const u8, err.GetBufferSize());
                eprintln!("live wallpaper shader: {}", String::from_utf8_lossy(msg));
            }
            return Err(e);
        }
        let code = code.ok_or_else(windows::core::Error::empty)?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
    }
}

impl GpuRenderer {
    /// `None` without a hardware GPU (a software device would burn the CPU).
    pub fn new() -> Option<Self> {
        unsafe {
            // On a laptop: the integrated GPU (see `gpu_pref`).
            let (device, ctx) = super::gpu_pref::create_device()?;
            let vs_code = compile(s!("vs"), s!("vs_4_0")).ok()?;
            let ps_code = compile(s!("ps"), s!("ps_4_0")).ok()?;
            let mut vs = None;
            device.CreateVertexShader(&vs_code, None, Some(&mut vs)).ok()?;
            let mut ps = None;
            device.CreatePixelShader(&ps_code, None, Some(&mut ps)).ok()?;
            let comp_code = compile_src(COMPOSITE, s!("ps_comp"), s!("ps_4_0")).ok()?;
            let mut ps_comp = None;
            device.CreatePixelShader(&comp_code, None, Some(&mut ps_comp)).ok()?;
            let cdesc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<CompParams>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut comp_cbuf = None;
            device.CreateBuffer(&cdesc, None, Some(&mut comp_cbuf)).ok()?;
            let sdesc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&sdesc, Some(&mut sampler)).ok()?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<Params>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut cbuf = None;
            device.CreateBuffer(&desc, None, Some(&mut cbuf)).ok()?;
            Some(Self {
                device,
                ctx,
                vs: vs?,
                ps: ps?,
                ps_comp: ps_comp?,
                comp_cbuf: comp_cbuf?,
                sampler: sampler?,
                cbuf: cbuf?,
                targets: Vec::new(),
            })
        }
    }

    fn target(&mut self, w: u32, h: u32) -> Option<&mut Target> {
        if !self.targets.iter().any(|t| (t.w, t.h) == (w, h)) {
            if self.targets.len() >= 4 {
                self.targets.remove(0);
            }
            unsafe {
                let mut desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    ..Default::default()
                };
                let mut tex = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut tex)).ok()?;
                let tex: ID3D11Texture2D = tex?;
                let mut rtv = None;
                self.device.CreateRenderTargetView(&tex, None, Some(&mut rtv)).ok()?;
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut s0 = None;
                let mut s1 = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut s0)).ok()?;
                self.device.CreateTexture2D(&desc, None, Some(&mut s1)).ok()?;
                self.targets.push(Target {
                    w,
                    h,
                    tex,
                    rtv: rtv?,
                    staging: [s0?, s1?],
                    frame: 0,
                    filled: [false; 2],
                });
            }
        }
        self.targets.iter_mut().find(|t| (t.w, t.h) == (w, h))
    }

    /// Render a frame of `w`×`h` and call `sink(rows, pitch)` with it.
    pub fn render(&mut self, w: u32, h: u32, p: &Params, sink: impl FnOnce(&[u8], u32)) -> bool {
        let ctx = self.ctx.clone();
        let (vs, ps, cbuf) = (self.vs.clone(), self.ps.clone(), self.cbuf.clone());
        let Some(t) = self.target(w, h) else {
            return false;
        };
        unsafe {
            ctx.UpdateSubresource(&cbuf, 0, None, p as *const Params as *const c_void, 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(t.rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(&vs, None);
            ctx.PSSetShader(&ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf)]));
            ctx.Draw(3, 0);

            let cur = t.frame % 2;
            ctx.CopyResource(&t.staging[cur], &t.tex);
            t.filled[cur] = true;
            // Key frames are rare (a few per second), so wait for this one: the
            // caller blends between exact key frames.
            let read = cur;
            t.frame += 1;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if ctx
                .Map(&t.staging[read], 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return false;
            }
            let bytes = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                (mapped.RowPitch * h) as usize,
            );
            sink(bytes, mapped.RowPitch);
            ctx.Unmap(&t.staging[read], 0);
        }
        true
    }
}

impl GpuRenderer {
    fn key_tex(&self, w: u32, h: u32) -> Option<KeyTex> {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let mut tex = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex)).ok()?;
            let tex: ID3D11Texture2D = tex?;
            let mut rtv = None;
            self.device.CreateRenderTargetView(&tex, None, Some(&mut rtv)).ok()?;
            let mut srv = None;
            self.device.CreateShaderResourceView(&tex, None, Some(&mut srv)).ok()?;
            Some(KeyTex { tex, rtv: rtv?, srv: srv? })
        }
    }

    /// A swap chain on `hwnd` (`w`×`h` pixels) with key frames of `key_w`×`key_h`.
    /// `None` if the window cannot take a flip-model swap chain.
    pub fn create_surface(&self, hwnd: HWND, w: u32, h: u32, key_w: u32, key_h: u32) -> Option<GpuSurface> {
        unsafe {
            let dxgi: IDXGIDevice = self.device.cast().ok()?;
            let adapter = dxgi.GetAdapter().ok()?;
            let factory: IDXGIFactory2 = adapter.GetParent().ok()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let swap = factory.CreateSwapChainForHwnd(&self.device, hwnd, &desc, None, None).ok()?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            let k0 = self.key_tex(key_w, key_h)?;
            let k1 = self.key_tex(key_w, key_h)?;
            Some(GpuSurface {
                out: Output::Swap { swap, back: None },
                w,
                h,
                key_w,
                key_h,
                keys: [k0, k1],
                stars: None,
            })
        }
    }

    /// Like `create_surface`, without a swap chain: frames are drawn into a
    /// texture and copied to `hwnd` through GDI.
    pub fn create_copied_surface(&self, hwnd: HWND, w: u32, h: u32, key_w: u32, key_h: u32) -> Option<GpuSurface> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut tex = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex)).ok()?;
            let tex = tex?;
            let mut rtv = None;
            self.device.CreateRenderTargetView(&tex, None, Some(&mut rtv)).ok()?;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut staging)).ok()?;
            let k0 = self.key_tex(key_w, key_h)?;
            let k1 = self.key_tex(key_w, key_h)?;
            Some(GpuSurface {
                out: Output::Copied { hwnd, tex, rtv: rtv?, staging: staging? },
                w,
                h,
                key_w,
                key_h,
                keys: [k0, k1],
                stars: None,
            })
        }
    }

    /// Upload the star layer: premultiplied BGR + twinkle phase in alpha, `w`×`h`.
    pub fn set_stars(&self, surf: &mut GpuSurface, bgra: &[u8]) -> bool {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: surf.w,
                Height: surf.h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr() as *const c_void,
                SysMemPitch: surf.w * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            if self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)).is_err() {
                return false;
            }
            let Some(tex) = tex else { return false };
            let mut srv = None;
            if self.device.CreateShaderResourceView(&tex, None, Some(&mut srv)).is_err() {
                return false;
            }
            surf.stars = srv;
            surf.stars.is_some()
        }
    }

    fn draw_fullscreen(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32, ps: &ID3D11PixelShader, cb: &ID3D11Buffer) {
        unsafe {
            let ctx = &self.ctx;
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            ctx.Draw(3, 0);
        }
    }

    /// Blend key `a` into key `b` by `blend`, add the stars, draw into `rtv`.
    #[allow(clippy::too_many_arguments)]
    fn composite(
        &self,
        rtv: &ID3D11RenderTargetView,
        w: u32,
        h: u32,
        a: &ID3D11ShaderResourceView,
        b: &ID3D11ShaderResourceView,
        stars: Option<ID3D11ShaderResourceView>,
        blend: f32,
        time: f32,
    ) {
        unsafe {
            let cp = CompParams {
                blend,
                time,
                stars_on: if stars.is_some() { 1.0 } else { 0.0 },
                width: w as f32,
                height: h as f32,
                _pad: [0.0; 3],
            };
            self.ctx.UpdateSubresource(&self.comp_cbuf, 0, None, &cp as *const CompParams as *const c_void, 0, 0);
            self.ctx.PSSetShaderResources(0, Some(&[Some(a.clone()), Some(b.clone()), stars]));
            self.ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.draw_fullscreen(rtv, w, h, &self.ps_comp, &self.comp_cbuf);
            self.ctx.PSSetShaderResources(0, Some(&[None, None, None]));
            // With FLIP_DISCARD the back buffer must be bound again after Present.
            self.ctx.OMSetRenderTargets(None, None);
        }
    }

    /// Render the scene into key frame `slot` (stays on the GPU).
    pub fn render_key(&self, surf: &GpuSurface, slot: usize, p: &Params) {
        self.render_key_tex(&surf.keys[slot], surf.key_w, surf.key_h, p);
    }

    fn render_key_tex(&self, key: &KeyTex, w: u32, h: u32, p: &Params) {
        unsafe {
            // Unbind the key textures from the pixel stage before drawing into one.
            self.ctx.PSSetShaderResources(0, Some(&[None, None, None]));
            self.ctx.UpdateSubresource(&self.cbuf, 0, None, p as *const Params as *const c_void, 0, 0);
        }
        self.draw_fullscreen(&key.rtv, w, h, &self.ps, &self.cbuf);
        // Unbind it as a target: a texture still bound for output reads as black
        // when the composite pass then samples it.
        unsafe { self.ctx.OMSetRenderTargets(None, None) };
    }

    /// Blend key `older` into the other one by `blend`, add the stars, present.
    /// `false` when the device is gone.
    pub fn present(&self, surf: &mut GpuSurface, older: usize, blend: f32, time: f32) -> bool {
        let (a, b) = (surf.keys[older].srv.clone(), surf.keys[1 - older].srv.clone());
        let (w, h) = (surf.w, surf.h);
        let stars = surf.stars.clone();
        let _ = &surf.keys[0].tex;
        unsafe {
            match &mut surf.out {
                Output::Swap { swap, back } => {
                    if back.is_none() {
                        let Ok(buf) = swap.GetBuffer::<ID3D11Texture2D>(0) else { return false };
                        let mut rtv = None;
                        if self.device.CreateRenderTargetView(&buf, None, Some(&mut rtv)).is_err() {
                            return false;
                        }
                        *back = rtv;
                    }
                    let Some(target) = back.clone() else { return false };
                    self.composite(&target, w, h, &a, &b, stars, blend, time);
                    let hr = swap.Present(1, DXGI_PRESENT(0));
                    !(hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET)
                }
                Output::Copied { hwnd, tex, rtv, staging } => {
                    self.composite(rtv, w, h, &a, &b, stars, blend, time);
                    self.ctx.CopyResource(&*staging, &*tex);
                    let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                    if self.ctx.Map(&*staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).is_err() {
                        return false;
                    }
                    let hdc = GetDC(*hwnd);
                    if !hdc.is_invalid() {
                        let mut bmi = BITMAPINFO::default();
                        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                        // Rows can be padded: the bitmap is as wide as a row
                        // really is, and only `w` columns of it are shown.
                        bmi.bmiHeader.biWidth = (map.RowPitch / 4) as i32;
                        bmi.bmiHeader.biHeight = -(h as i32);
                        bmi.bmiHeader.biPlanes = 1;
                        bmi.bmiHeader.biBitCount = 32;
                        bmi.bmiHeader.biCompression = BI_RGB.0;
                        SetDIBitsToDevice(hdc, 0, 0, w, h, 0, 0, 0, h, map.pData, &bmi, DIB_RGB_COLORS);
                        ReleaseDC(*hwnd, hdc);
                    }
                    self.ctx.Unmap(&*staging, 0);
                    true
                }
            }
        }
    }
}

impl GpuRenderer {
    /// Finish destroying released swap chains now. A flip-model chain is
    /// destroyed lazily, and a new one cannot be made for the same window
    /// until that has happened.
    pub fn flush(&self) {
        unsafe {
            self.ctx.ClearState();
            self.ctx.Flush();
        }
    }

    /// The driver removed or reset the device: everything made on it is gone.
    pub fn is_lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }
}

impl Drop for GpuRenderer {
    fn drop(&mut self) {
        unsafe {
            self.ctx.ClearState();
            self.ctx.Flush();
        }
        let _ = self.device.cast::<windows::core::IUnknown>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a GPU"]
    fn key_frame_crossfade_never_goes_dark() {
        let r = GpuRenderer::new().expect("gpu");
        let (kw, kh, w, h) = (64u32, 40u32, 128u32, 80u32);
        let keys = [r.key_tex(kw, kh).unwrap(), r.key_tex(kw, kh).unwrap()];
        let out = r.key_tex(w, h).unwrap();
        let p = |time: f32| Params {
            time,
            width: kw as f32,
            height: kh as f32,
            scene: GpuScene::Smoke as u32 as f32,
            colors: [[0.05, 0.05, 0.08, 1.0], [0.3, 0.4, 0.6, 1.0], [0.5, 0.6, 0.9, 1.0], [0.9, 0.5, 0.3, 1.0], [1.0, 1.0, 1.0, 1.0]],
            light: 0.0,
            _pad: [0.0; 3],
        };
        let mean = |r: &GpuRenderer| -> f32 {
            unsafe {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                let mut st = None;
                r.device.CreateTexture2D(&desc, None, Some(&mut st)).unwrap();
                let st = st.unwrap();
                r.ctx.CopyResource(&st, &out.tex);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                r.ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let mut sum = 0f64;
                for y in 0..h as usize {
                    let row = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w as usize * 4);
                    for px in row.chunks(4) {
                        sum += (px[0] as f64 + px[1] as f64 + px[2] as f64) / 3.0;
                    }
                }
                r.ctx.Unmap(&st, 0);
                (sum / (w * h) as f64) as f32
            }
        };
        // Same sequence as wallpaper::render_gpu at 30 fps with 12 key frames a second.
        let step = 1.0 / 12.0;
        let mut key_t = 0.0f32;
        let mut older = 0usize;
        r.render_key_tex(&keys[0], kw, kh, &p(0.0));
        r.render_key_tex(&keys[1], kw, kh, &p(step));
        let mut vals = Vec::new();
        for f in 0..30 {
            let t = f as f32 / 30.0;
            if t >= key_t + step {
                let stale = older;
                older = 1 - stale;
                key_t += step;
                r.render_key_tex(&keys[stale], kw, kh, &p(key_t + step));
            }
            let blend = ((t - key_t) / step).clamp(0.0, 1.0);
            r.composite(&out.rtv, w, h, &keys[older].srv, &keys[1 - older].srv, None, blend, t);
            vals.push(mean(&r));
        }
        println!("crossfade means: {vals:?}");
        let (lo, hi) = vals.iter().fold((f32::MAX, 0f32), |(a, b), &v| (a.min(v), b.max(v)));
        assert!(lo > hi * 0.9, "brightness dips from {hi} to {lo}");
    }

    /// The nebula must stay in view for the whole loop, and the loop must close.
    #[test]
    #[ignore]
    fn nebula_stays_on_screen_all_loop() {
        let mut r = GpuRenderer::new().expect("hardware D3D11 device and shaders");
        let frame = |r: &mut GpuRenderer, time: f32| -> (usize, Vec<u8>) {
            let p = Params {
                time,
                width: 96.0,
                height: 54.0,
                scene: GpuScene::Nebula as u32 as f32,
                colors: [[0.01, 0.01, 0.03, 1.0], [0.1, 0.2, 0.4, 1.0], [0.1, 0.7, 0.8, 1.0], [0.9, 0.5, 0.2, 1.0], [1.0, 1.0, 1.0, 1.0]],
                light: 0.0,
                _pad: [0.0; 3],
            };
            let mut lit = 0usize;
            let mut px = Vec::new();
            assert!(r.render(96, 54, &p, |rows, pitch| {
                for y in 0..54usize {
                    let row = &rows[y * pitch as usize..y * pitch as usize + 96 * 4];
                    lit += row.chunks(4).filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 90).count();
                    px.extend_from_slice(row);
                }
            }));
            (lit, px)
        };
        let mut least = usize::MAX;
        for i in 0..48 {
            let t = i as f32 * (LOOP_SECONDS as f32 / 48.0);
            let (lit, px) = frame(&mut r, t);
            least = least.min(lit);
            if let Ok(dir) = std::env::var("IRIDIO_DUMP_DIR") {
                if i % 8 == 0 {
                    let mut bmp = Vec::new();
                    let (w, h) = (96u32, 54u32);
                    bmp.extend_from_slice(b"BM");
                    bmp.extend_from_slice(&(54 + w * h * 4).to_le_bytes());
                    bmp.extend_from_slice(&[0; 4]);
                    bmp.extend_from_slice(&54u32.to_le_bytes());
                    bmp.extend_from_slice(&40u32.to_le_bytes());
                    bmp.extend_from_slice(&(w as i32).to_le_bytes());
                    bmp.extend_from_slice(&(-(h as i32)).to_le_bytes());
                    bmp.extend_from_slice(&1u16.to_le_bytes());
                    bmp.extend_from_slice(&32u16.to_le_bytes());
                    bmp.extend_from_slice(&[0; 24]);
                    bmp.extend_from_slice(&px);
                    let _ = std::fs::write(format!("{dir}/nebula_{i:02}.bmp"), bmp);
                }
            }
            println!("t={t:>6.0}s lit {lit}/5184");
        }
        assert!(least > 5184 / 8, "the nebula nearly left the screen: {least}/5184 lit");
        let (_, a) = frame(&mut r, 0.0);
        let (_, b) = frame(&mut r, LOOP_SECONDS as f32);
        let diff: u32 = a.iter().zip(&b).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs()).sum();
        assert!(diff < a.len() as u32, "the loop does not close: {diff}");
    }

    #[test]
    #[ignore]
    fn shaders_compile_and_draw_every_scene() {
        let mut r = GpuRenderer::new().expect("hardware D3D11 device and shaders");
        for scene in [GpuScene::Silk, GpuScene::Smoke, GpuScene::Pour, GpuScene::Nebula] {
            let p = Params {
                time: 12.0,
                width: 64.0,
                height: 40.0,
                scene: scene as u32 as f32,
                colors: [[0.05, 0.1, 0.1, 1.0], [0.1, 0.4, 0.4, 1.0], [0.2, 0.8, 0.7, 1.0], [0.3, 0.5, 0.9, 1.0], [0.9, 1.0, 1.0, 1.0]],
                light: 0.0,
                _pad: [0.0; 3],
            };
            let mut lit = 0usize;
            assert!(r.render(64, 40, &p, |rows, pitch| {
                for y in 0..40usize {
                    let row = &rows[y * pitch as usize..y * pitch as usize + 64 * 4];
                    lit += row.chunks(4).filter(|px| px[0] as u32 + px[1] as u32 + px[2] as u32 > 30).count();
                }
            }));
            println!("{scene:?}: {lit}/2560 pixels lit");
            assert!(lit > 200, "{scene:?} drew almost nothing");
        }
    }
}
