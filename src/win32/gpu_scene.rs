//! Live-wallpaper scenes drawn by a pixel shader on the GPU (Direct3D 11).
//!
//! The scene is rendered at a low resolution into a texture, copied back
//! through a pair of staging textures (one frame of latency, so the CPU never
//! waits for the GPU) and handed to the caller as BGRA rows, which the
//! wallpaper window uploads into its Direct2D layer and stretches.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{s, Interface};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

/// Which shader to run (matches `Params::scene`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuScene {
    Silk = 0,
    Smoke = 1,
    Pour = 2,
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
float fbm(float2 p, int oct) {
    float v = 0.0, a = 0.5;
    const float2x2 m = float2x2(1.6, 1.2, -1.2, 1.6);
    [unroll(6)] for (int i = 0; i < oct; i++) { v += a * noise(p); p = mul(m, p); a *= 0.5; }
    return v;
}

// Liquid silk: broad diagonal folds with a glossy highlight along each crest.
float silk_h(float2 p, float t) {
    float w = 1.6 * fbm(p * 0.32 + float2(t * 0.018, -t * 0.012), 4)
            + 0.7 * fbm(p * 0.65 + float2(-t * 0.011, t * 0.016) + 3.7, 3);
    float d = dot(p, float2(0.78, 0.62));
    float s = sin(d * 4.6 + w * 5.0 + t * 0.06);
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
    float2 q = float2(fbm(p + float2(0.0, t * 0.04), 5), fbm(p + float2(5.2, 1.3) - t * 0.03, 5));
    float2 r = float2(fbm(p + 3.5 * q + float2(1.7, 9.2) + t * 0.025, 5),
                      fbm(p + 3.5 * q + float2(8.3, 2.8) - t * 0.02, 5));
    float f = fbm(p + 3.0 * r, 5);
    float3 col = lerp(c_dark.rgb, c_base.rgb, smoothstep(0.25, 0.75, f));
    col = lerp(col, c_a.rgb, smoothstep(0.55, 0.95, length(q) * f));
    float rim = 1.0 - smoothstep(0.0, 0.035, abs(f - 0.62));
    col += c_hi.rgb * rim * 0.55;
    return col;
}

// Acrylic pour: marbled bands of the palette with thin pale lacing.
float3 pour(float2 p, float t) {
    float2 q = float2(fbm(p * 0.8 + t * 0.02, 5), fbm(p * 0.8 + float2(3.1, 7.4) - t * 0.018, 5));
    float f = fbm(p * 0.6 + 2.8 * q, 5) * 3.2 + p.y * 0.18;
    float band = frac(f);
    int k = (int)abs(floor(f)) % 4;
    float3 a = k == 0 ? c_dark.rgb : (k == 1 ? c_base.rgb : (k == 2 ? c_a.rgb : c_b.rgb));
    float3 b = k == 0 ? c_base.rgb : (k == 1 ? c_a.rgb : (k == 2 ? c_b.rgb : c_dark.rgb));
    float3 col = lerp(a, b, smoothstep(0.82, 1.0, band));
    float lace = 1.0 - smoothstep(0.0, 0.03, abs(band - 0.9));
    col = lerp(col, c_hi.rgb, lace * 0.75);
    return col;
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    float2 uv = pos.xy / height;
    float t = time;
    float3 col = scene < 0.5 ? silk(uv * 2.4, t) : (scene < 1.5 ? smoke(uv * 2.2, t) : pour(uv * 1.6, t));
    // Soft vignette keeps the icons readable.
    float2 c = pos.xy / float2(width, height) - 0.5;
    float v = 1.0 - dot(c, c) * (light > 0.5 ? 0.35 : 0.9);
    col *= v;
    return float4(saturate(col), 1.0);
}
"#;

pub struct GpuRenderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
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
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    unsafe {
        let r = D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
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
            let mut device = None;
            let mut ctx = None;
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
            let device: ID3D11Device = device?;
            let ctx: ID3D11DeviceContext = ctx?;
            let vs_code = compile(s!("vs"), s!("vs_4_0")).ok()?;
            let ps_code = compile(s!("ps"), s!("ps_4_0")).ok()?;
            let mut vs = None;
            device.CreateVertexShader(&vs_code, None, Some(&mut vs)).ok()?;
            let mut ps = None;
            device.CreatePixelShader(&ps_code, None, Some(&mut ps)).ok()?;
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

    /// Render a frame of `w`×`h` and call `sink(rows, pitch)` with the most
    /// recent finished frame (the one before this, or this one on the first call).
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
            // Read the previous frame (already finished); on the very first frame, this one.
            let read = if t.filled[1 - cur] { 1 - cur } else { cur };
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
    fn shaders_compile_and_draw_every_scene() {
        let mut r = GpuRenderer::new().expect("hardware D3D11 device and shaders");
        for scene in [GpuScene::Silk, GpuScene::Smoke, GpuScene::Pour] {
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
