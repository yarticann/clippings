use std::time::Instant;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_SAMPLER_DESC, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
    ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};
use windows::core::{Interface, PCSTR, s};
use windows_capture::dxgi_duplication_api::DxgiDuplicationFrame;

type CaptureResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CursorKind {
    Color,
    MaskedColor,
    Monochrome,
}

pub struct CursorCompositor {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: ID3D11Texture2D,
    output_rtv: ID3D11RenderTargetView,
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
    scaled_output: Option<ID3D11Texture2D>,
    scaled_output_rtv: Option<ID3D11RenderTargetView>,
    scaled_source_ptr: usize,
    scaled_source_srv: Option<ID3D11ShaderResourceView>,
    vertex_shader: ID3D11VertexShader,
    scale_shader: ID3D11PixelShader,
    color_shader: ID3D11PixelShader,
    masked_shader: ID3D11PixelShader,
    mono_shader: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    scale_sampler: ID3D11SamplerState,
    source_ptr: usize,
    source_srv: Option<ID3D11ShaderResourceView>,
    cursor_texture: Option<ID3D11Texture2D>,
    cursor_srv: Option<ID3D11ShaderResourceView>,
    cursor_kind: Option<CursorKind>,
    cursor_width: u32,
    cursor_height: u32,
    hotspot_x: i32,
    hotspot_y: i32,
    pointer_x: i32,
    pointer_y: i32,
    pointer_visible: bool,
    position_updates: u64,
    shape_updates: u64,
    color_shape_updates: u64,
    masked_shape_updates: u64,
    mono_shape_updates: u64,
    composition_frames: u64,
    composition_total_ns: u64,
    composition_max_ns: u64,
}

impl CursorCompositor {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source_width: u32,
        source_height: u32,
        output_width: u32,
        output_height: u32,
    ) -> CaptureResult<Self> {
        let mut output_desc = D3D11_TEXTURE2D_DESC::default();
        output_desc.Width = source_width;
        output_desc.Height = source_height;
        output_desc.MipLevels = 1;
        output_desc.ArraySize = 1;
        output_desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        output_desc.SampleDesc = DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        };
        output_desc.Usage = D3D11_USAGE_DEFAULT;
        output_desc.BindFlags = (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32;

        let mut output = None;
        unsafe {
            device.CreateTexture2D(&output_desc, None, Some(&mut output))?;
        }
        let output = output.ok_or("D3D11 did not create the cursor-composited output texture")?;
        let mut output_rtv = None;
        unsafe {
            device.CreateRenderTargetView(&output, None, Some(&mut output_rtv))?;
        }
        let output_rtv = output_rtv.ok_or("D3D11 did not create the output render-target view")?;

        let (scaled_output, scaled_output_rtv) =
            if (source_width, source_height) == (output_width, output_height) {
                (None, None)
            } else {
                let mut scaled_desc = D3D11_TEXTURE2D_DESC::default();
                scaled_desc.Width = output_width;
                scaled_desc.Height = output_height;
                scaled_desc.MipLevels = 1;
                scaled_desc.ArraySize = 1;
                scaled_desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
                scaled_desc.SampleDesc = DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                };
                scaled_desc.Usage = D3D11_USAGE_DEFAULT;
                scaled_desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                let mut texture = None;
                unsafe { device.CreateTexture2D(&scaled_desc, None, Some(&mut texture))? };
                let texture = texture.ok_or("D3D11 did not create the scaled output texture")?;
                let mut rtv = None;
                unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut rtv))? };
                (
                    Some(texture),
                    Some(rtv.ok_or("D3D11 did not create the scaled output view")?),
                )
            };

        let vertex_source = r#"
struct VSOut { float4 position : SV_Position; float2 uv : TEXCOORD0; };
VSOut vs_main(uint id : SV_VertexID) {
    VSOut o;
    if (id == 0) { o.position = float4(-1.0, -1.0, 0.0, 1.0); o.uv = float2(0.0, 1.0); }
    else if (id == 1) { o.position = float4(-1.0, 3.0, 0.0, 1.0); o.uv = float2(0.0, -1.0); }
    else { o.position = float4(3.0, -1.0, 0.0, 1.0); o.uv = float2(2.0, 1.0); }
    return o;
}
"#;
        let pixel_source = r#"
Texture2D<float4> Desktop : register(t0);
Texture2D<float4> Cursor : register(t1);
SamplerState PointSampler : register(s0);
struct PSIn { float4 position : SV_Position; float2 uv : TEXCOORD0; };
float4 ps_color(PSIn i) : SV_Target {
    float4 bg = Desktop.Load(int3((int2)i.position.xy, 0));
    float4 c = Cursor.Sample(PointSampler, i.uv);
    return float4(c.rgb + bg.rgb * (1.0 - c.a), bg.a);
}
float4 ps_masked(PSIn i) : SV_Target {
    float4 bg = Desktop.Load(int3((int2)i.position.xy, 0));
    float4 c = Cursor.Sample(PointSampler, i.uv);
    uint3 b = (uint3)round(saturate(bg.rgb) * 255.0);
    uint3 p = (uint3)round(saturate(c.rgb) * 255.0);
    uint3 result = (c.a < 0.5) ? (b ^ p) : p;
    return float4((float3)result / 255.0, bg.a);
}
float4 ps_mono(PSIn i) : SV_Target {
    float4 bg = Desktop.Load(int3((int2)i.position.xy, 0));
    float4 c = Cursor.Sample(PointSampler, i.uv);
    float a = step(0.5, c.r);
    float x = step(0.5, c.g);
    float3 result = a * (x * (1.0 - bg.rgb) + (1.0 - x) * bg.rgb) + (1.0 - a) * x;
    return float4(result, bg.a);
}
"#;

        let vertex_shader = create_vertex_shader(device, vertex_source)?;
        let color_shader = create_pixel_shader(device, pixel_source, "ps_color")?;
        let masked_shader = create_pixel_shader(device, pixel_source, "ps_masked")?;
        let mono_shader = create_pixel_shader(device, pixel_source, "ps_mono")?;
        let scale_shader = create_pixel_shader(
            device,
            r#"
Texture2D<float4> Desktop : register(t0);
SamplerState PointSampler : register(s0);
struct PSIn { float4 position : SV_Position; float2 uv : TEXCOORD0; };
float4 ps_scale(PSIn i) : SV_Target { return Desktop.Sample(PointSampler, i.uv); }
"#,
            "ps_scale",
        )?;

        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: windows::Win32::Graphics::Direct3D11::D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut sampler = None;
        unsafe {
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
        }
        let sampler = sampler.ok_or("D3D11 did not create the cursor sampler")?;
        let scale_sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: windows::Win32::Graphics::Direct3D11::D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut scale_sampler = None;
        unsafe {
            device.CreateSamplerState(&scale_sampler_desc, Some(&mut scale_sampler))?;
        }
        let scale_sampler = scale_sampler.ok_or("D3D11 did not create the scaling sampler")?;

        Ok(Self {
            device: device.clone(),
            context: context.clone(),
            output,
            output_rtv,
            source_width,
            source_height,
            output_width,
            output_height,
            scaled_output,
            scaled_output_rtv,
            scaled_source_ptr: 0,
            scaled_source_srv: None,
            vertex_shader,
            scale_shader,
            color_shader,
            masked_shader,
            mono_shader,
            sampler,
            scale_sampler,
            source_ptr: 0,
            source_srv: None,
            cursor_texture: None,
            cursor_srv: None,
            cursor_kind: None,
            cursor_width: 0,
            cursor_height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            pointer_x: 0,
            pointer_y: 0,
            pointer_visible: false,
            position_updates: 0,
            shape_updates: 0,
            color_shape_updates: 0,
            masked_shape_updates: 0,
            mono_shape_updates: 0,
            composition_frames: 0,
            composition_total_ns: 0,
            composition_max_ns: 0,
        })
    }

    pub fn update_from_frame(&mut self, frame: &DxgiDuplicationFrame<'_>) -> CaptureResult<()> {
        let info = frame.frame_info();

        if info.LastMouseUpdateTime != 0 {
            self.pointer_x = info.PointerPosition.Position.x;
            self.pointer_y = info.PointerPosition.Position.y;
            self.pointer_visible = info.PointerPosition.Visible.as_bool();
            self.position_updates += 1;
        }

        if info.PointerShapeBufferSize > 0 {
            let mut bytes = vec![0u8; info.PointerShapeBufferSize as usize];
            let mut required = 0u32;
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            unsafe {
                frame.duplication().GetFramePointerShape(
                    info.PointerShapeBufferSize,
                    bytes.as_mut_ptr().cast(),
                    &mut required,
                    &mut shape,
                )?;
            }
            bytes.truncate(required as usize);
            self.install_shape(&bytes, &shape)?;
            self.shape_updates += 1;
            match self.cursor_kind {
                Some(CursorKind::Color) => self.color_shape_updates += 1,
                Some(CursorKind::MaskedColor) => self.masked_shape_updates += 1,
                Some(CursorKind::Monochrome) => self.mono_shape_updates += 1,
                None => {}
            }
        }
        Ok(())
    }

    fn install_shape(
        &mut self,
        bytes: &[u8],
        shape: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    ) -> CaptureResult<()> {
        let (kind, width, height, pixels, pitch) =
            if shape.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
                let height = shape.Height;
                let pitch = shape.Pitch;
                let needed = (pitch as usize).saturating_mul(height as usize);
                if width_or_empty(shape.Width, height) || bytes.len() < needed {
                    return Err("DXGI returned an invalid color cursor shape buffer".into());
                }
                (
                    CursorKind::Color,
                    shape.Width,
                    height,
                    bytes[..needed].to_vec(),
                    pitch,
                )
            } else if shape.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
                let height = shape.Height;
                let pitch = shape.Pitch;
                let needed = (pitch as usize).saturating_mul(height as usize);
                if width_or_empty(shape.Width, height) || bytes.len() < needed {
                    return Err("DXGI returned an invalid masked-color cursor shape buffer".into());
                }
                (
                    CursorKind::MaskedColor,
                    shape.Width,
                    height,
                    bytes[..needed].to_vec(),
                    pitch,
                )
            } else if shape.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
                let height = shape.Height / 2;
                let source_pitch = shape.Pitch as usize;
                if width_or_empty(shape.Width, height) || shape.Height % 2 != 0 {
                    return Err("DXGI returned an invalid monochrome cursor dimensions".into());
                }
                // Expand the two monochrome bitplanes only when DXGI reports a
                // shape change; the helper validates every size before allocation.
                let expanded = expand_monochrome_shape(bytes, shape.Width, height, source_pitch)?;
                let pitch = shape
                    .Width
                    .checked_mul(4)
                    .ok_or("monochrome cursor row pitch overflow")?;
                (CursorKind::Monochrome, shape.Width, height, expanded, pitch)
            } else {
                return Err(format!("Unsupported DXGI cursor shape type {}", shape.Type).into());
            };

        let recreate = self.cursor_texture.is_none()
            || self.cursor_width != width
            || self.cursor_height != height
            || self.cursor_kind != Some(kind);

        if recreate {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            desc.Width = width;
            desc.Height = height;
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.SampleDesc = DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            };
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: pitch,
                SysMemSlicePitch: pitch.saturating_mul(height),
            };
            let mut texture = None;
            unsafe {
                self.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut texture))?;
            }
            let texture = texture.ok_or("D3D11 did not create the cursor texture")?;
            let mut srv = None;
            unsafe {
                self.device
                    .CreateShaderResourceView(&texture, None, Some(&mut srv))?;
            }
            self.cursor_texture = Some(texture);
            self.cursor_srv = Some(srv.ok_or("D3D11 did not create the cursor shader view")?);
        } else if let Some(texture) = self.cursor_texture.as_ref() {
            unsafe {
                self.context.UpdateSubresource(
                    texture,
                    0,
                    None,
                    pixels.as_ptr().cast(),
                    pitch,
                    pitch.saturating_mul(height),
                );
            }
        }

        self.cursor_kind = Some(kind);
        self.cursor_width = width;
        self.cursor_height = height;
        self.hotspot_x = shape.HotSpot.x;
        self.hotspot_y = shape.HotSpot.y;
        Ok(())
    }

    pub fn compose(&mut self, frame: &DxgiDuplicationFrame<'_>) -> CaptureResult<ID3D11Texture2D> {
        self.compose_texture(frame.texture())
    }

    /// Composites the most recent desktop image from an independently owned texture.
    /// This lets DXGI frames be released before acquiring the next update.
    pub fn compose_texture(&mut self, source: &ID3D11Texture2D) -> CaptureResult<ID3D11Texture2D> {
        let composed =
            if self.pointer_visible && self.cursor_srv.is_some() && self.cursor_kind.is_some() {
                self.compose_cursor(source)?
            } else {
                source.clone()
            };
        if self.scaled_output.is_some() {
            self.scale_texture(&composed)
        } else {
            Ok(composed)
        }
    }

    fn compose_cursor(&mut self, source: &ID3D11Texture2D) -> CaptureResult<ID3D11Texture2D> {
        let compose_started = Instant::now();
        let source_ptr = source.as_raw() as usize;
        if self.source_ptr != source_ptr || self.source_srv.is_none() {
            let mut srv = None;
            unsafe {
                self.device
                    .CreateShaderResourceView(source, None, Some(&mut srv))?;
            }
            self.source_srv = Some(srv.ok_or("D3D11 did not create the desktop shader view")?);
            self.source_ptr = source_ptr;
        }
        unsafe { self.context.CopyResource(&self.output, source) };

        let viewport = D3D11_VIEWPORT {
            TopLeftX: (self.pointer_x - self.hotspot_x) as f32,
            TopLeftY: (self.pointer_y - self.hotspot_y) as f32,
            Width: self.cursor_width as f32,
            Height: self.cursor_height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let source_views = [self.source_srv.clone(), self.cursor_srv.clone()];
        let sampler = [Some(self.sampler.clone())];
        let render_targets = [Some(self.output_rtv.clone())];
        unsafe {
            self.context
                .OMSetRenderTargets(Some(&render_targets), None::<&ID3D11DepthStencilView>);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(Some(&self.vertex_shader), None);
            let pixel_shader = match self.cursor_kind.unwrap() {
                CursorKind::Color => &self.color_shader,
                CursorKind::MaskedColor => &self.masked_shader,
                CursorKind::Monochrome => &self.mono_shader,
            };
            self.context.PSSetShader(Some(pixel_shader), None);
            self.context.PSSetShaderResources(0, Some(&source_views));
            self.context.PSSetSamplers(0, Some(&sampler));
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, Some(&[None, None]));
            self.context
                .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        }
        let elapsed_ns = compose_started.elapsed().as_nanos() as u64;
        self.composition_frames += 1;
        self.composition_total_ns += elapsed_ns;
        self.composition_max_ns = self.composition_max_ns.max(elapsed_ns);
        Ok(self.output.clone())
    }

    fn scale_texture(&mut self, source: &ID3D11Texture2D) -> CaptureResult<ID3D11Texture2D> {
        let source_ptr = source.as_raw() as usize;
        if self.scaled_source_ptr != source_ptr || self.scaled_source_srv.is_none() {
            let mut srv = None;
            unsafe {
                self.device
                    .CreateShaderResourceView(source, None, Some(&mut srv))?;
            }
            self.scaled_source_srv =
                Some(srv.ok_or("D3D11 did not create the scaling source view")?);
            self.scaled_source_ptr = source_ptr;
        }
        let output = self
            .scaled_output
            .as_ref()
            .ok_or("scaled output texture was not initialized")?;
        let output_rtv = self
            .scaled_output_rtv
            .as_ref()
            .ok_or("scaled output view was not initialized")?;
        let [left, top, width, height] = fit_viewport(
            self.source_width,
            self.source_height,
            self.output_width,
            self.output_height,
        );
        let viewport = D3D11_VIEWPORT {
            TopLeftX: left,
            TopLeftY: top,
            Width: width,
            Height: height,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let render_targets = [Some(output_rtv.clone())];
        unsafe {
            self.context
                .ClearRenderTargetView(output_rtv, &[0.0, 0.0, 0.0, 1.0]);
            self.context
                .OMSetRenderTargets(Some(&render_targets), None::<&ID3D11DepthStencilView>);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(Some(&self.vertex_shader), None);
            self.context.PSSetShader(Some(&self.scale_shader), None);
            self.context
                .PSSetShaderResources(0, Some(&[self.scaled_source_srv.clone()]));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.scale_sampler.clone())]));
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, Some(&[None]));
            self.context
                .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        }
        Ok(output.clone())
    }

    pub fn cursor_status(&self) -> (bool, bool, u64, u64, u64, u64, u64) {
        (
            self.pointer_visible,
            self.cursor_srv.is_some(),
            self.position_updates,
            self.shape_updates,
            self.color_shape_updates,
            self.masked_shape_updates,
            self.mono_shape_updates,
        )
    }

    pub fn composition_metrics(&self) -> (u64, u64, u64) {
        (
            self.composition_frames,
            self.composition_total_ns,
            self.composition_max_ns,
        )
    }
}

fn fit_viewport(
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
) -> [f32; 4] {
    let scale = (output_width as f32 / source_width as f32)
        .min(output_height as f32 / source_height as f32);
    let width = source_width as f32 * scale;
    let height = source_height as f32 * scale;
    [
        (output_width as f32 - width) * 0.5,
        (output_height as f32 - height) * 0.5,
        width,
        height,
    ]
}

#[cfg(test)]
mod scaling_tests {
    use super::fit_viewport;

    #[test]
    fn scaling_fits_and_centers_without_changing_aspect_ratio() {
        let [left, top, width, height] = fit_viewport(3440, 1440, 1920, 1080);
        assert!((width / height - 3440.0 / 1440.0).abs() < 0.0001);
        assert!(left.abs() < 0.001);
        assert!(top > 100.0);
        assert!((top * 2.0 + height - 1080.0).abs() < 0.01);
    }
}

fn expand_monochrome_shape(
    bytes: &[u8],
    width: u32,
    height: u32,
    source_pitch: usize,
) -> CaptureResult<Vec<u8>> {
    let needed = source_pitch
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(2))
        .ok_or("monochrome cursor dimensions overflow")?;
    if width == 0 || height == 0 || source_pitch < (width as usize + 7) / 8 || bytes.len() < needed
    {
        return Err("invalid monochrome cursor buffer".into());
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or("monochrome cursor pixel count overflow")?;
    let mut expanded = vec![
        0u8;
        pixel_count
            .checked_mul(4)
            .ok_or("monochrome cursor output size overflow")?
    ];
    for y in 0..height as usize {
        let and_row = &bytes[y * source_pitch..(y + 1) * source_pitch];
        let xor_row =
            &bytes[(y + height as usize) * source_pitch..(y + height as usize + 1) * source_pitch];
        for x in 0..width as usize {
            let bit = 0x80 >> (x & 7);
            let and_value = if and_row[x >> 3] & bit != 0 { 255 } else { 0 };
            let xor_value = if xor_row[x >> 3] & bit != 0 { 255 } else { 0 };
            let dst = (y * width as usize + x) * 4;
            expanded[dst] = 0;
            expanded[dst + 1] = xor_value;
            expanded[dst + 2] = and_value;
            expanded[dst + 3] = 255;
        }
    }
    Ok(expanded)
}

fn width_or_empty(width: u32, height: u32) -> bool {
    width == 0 || height == 0
}

fn compile_shader(source: &str, entry: PCSTR, target: PCSTR) -> CaptureResult<Vec<u8>> {
    let mut code = None;
    let mut errors = None;
    unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )?;
    }
    let code = code.ok_or("D3DCompile returned no shader bytecode")?;
    let data = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(data.to_vec())
}

fn create_vertex_shader(device: &ID3D11Device, source: &str) -> CaptureResult<ID3D11VertexShader> {
    let bytecode = compile_shader(source, s!("vs_main"), s!("vs_5_0"))?;
    let mut shader = None;
    unsafe {
        device.CreateVertexShader(&bytecode, None, Some(&mut shader))?;
    }
    shader.ok_or_else(|| "D3D11 did not create the cursor vertex shader".into())
}

fn create_pixel_shader(
    device: &ID3D11Device,
    source: &str,
    entry: &'static str,
) -> CaptureResult<ID3D11PixelShader> {
    let entry_c = std::ffi::CString::new(entry)?;
    let bytecode = compile_shader(source, PCSTR(entry_c.as_ptr().cast()), s!("ps_5_0"))?;
    let mut shader = None;
    unsafe {
        device.CreatePixelShader(&bytecode, None, Some(&mut shader))?;
    }
    shader.ok_or_else(|| format!("D3D11 did not create cursor pixel shader {entry}").into())
}

#[cfg(test)]
mod tests {
    use super::expand_monochrome_shape;
    #[test]
    fn monochrome_expansion_preserves_and_xor_planes() {
        // One 8-pixel row: AND=10101010, XOR=11001100.
        let input = [0b1010_1010, 0b1100_1100];
        let out = expand_monochrome_shape(&input, 8, 1, 1).unwrap();
        for x in 0..8 {
            let i = x * 4;
            let and = if (input[0] & (0x80 >> x)) != 0 {
                255
            } else {
                0
            };
            let xor = if (input[1] & (0x80 >> x)) != 0 {
                255
            } else {
                0
            };
            assert_eq!(out[i + 2], and);
            assert_eq!(out[i + 1], xor);
            assert_eq!(out[i + 3], 255);
        }
    }
    #[test]
    fn rejects_truncated_monochrome_data() {
        assert!(expand_monochrome_shape(&[0], 8, 1, 1).is_err());
    }
}
