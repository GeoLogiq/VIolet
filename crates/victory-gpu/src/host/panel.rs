//! The run's numbers on the picture (`VICTORY_PANEL=1`; off by
//! default; F3 shows and hides it while our window has the focus): white
//! text on a dark box the picture shows through (drawn with blending,
//! [`BOX_OPACITY`]; the text keeps a solid outline), or (`VICTORY_PANEL_STYLE=compact`) outlined text
//! without a background, in the upper left corner of what is shown, so that a
//! screenshot carries them, with what it costs itself on the submitting
//! thread. Made again twice a second from the counters of
//! the frame-rate line, memory and textures; a frame itself only copies from
//! a buffer in the card's memory. Copied onto the swap chain's
//! buffer, behind the title's picture: saved frames and the frame recorder
//! see the title's own.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F3;

use super::dots::{BOX, CELL, GLYPH, NAME, RATE, VALUE, card_buffer, colours, copy_box, expanded, glyph, key_pressed, put};
use super::{Host, HostList, transition};

/// How often the numbers change.
const EVERY: Duration = Duration::from_millis(500);

/// Characters in a line, lines, and the box's rim in dots.
const COLUMNS: u32 = 36;
/// The rows below the head: nine pairs, a rule, three lines of the PC's own.
const PAIRS: u32 = 12;
const NOTES: u32 = 3;
/// Dots of the head (the rate at twice the size) and of the rule.
const HEAD: u32 = 2 * CELL.1 + 2;
const RULE: u32 = 5;
const RIM: u32 = 5;
const COMPACT_COLUMNS: u32 = 18;
const COMPACT_ROWS: u32 = 2;

/// The texts are put into one of these in turn: the card reads the others,
/// at most half a second old.
const UPLOADS: usize = 4;

/// How much of the picture behind the full box hides (of 255): the title's
/// interface shows through the rest. The text and a dot around it are solid.
const BOX_OPACITY: u8 = 140;

/// The full box drawn with blending: the picture's dots as R8G8B8A8 words in
/// the card's buffer, each with its opacity, read by a pixel shader.
const BLEND_SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), DescriptorTable(SRV(t0))"
cbuffer C : register(b0) { uint pitch_words; };
ByteAddressBuffer picture : register(t0);
[RootSignature(RS)]
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
[RootSignature(RS)]
float4 ps(float4 at : SV_Position) : SV_Target {
    uint2 q = uint2(at.xy);
    uint v = picture.Load((q.y * pitch_words + q.x) * 4);
    return float4(v & 255, (v >> 8) & 255, (v >> 16) & 255, v >> 24) / 255.0;
}
"#;

/// The blending pass's root signature and shaders, made once.
struct BlendCode {
    root: ID3D12RootSignature,
    vs: Vec<u8>,
    ps: Vec<u8>,
}
// SAFETY: D3D12 objects are free-threaded; the code is only read.
unsafe impl Send for BlendCode {}
// SAFETY: as above.
unsafe impl Sync for BlendCode {}

fn blend_code(host: &Host) -> Option<&'static BlendCode> {
    static CODE: OnceLock<Option<BlendCode>> = OnceLock::new();
    CODE.get_or_init(|| {
        use windows::core::s;
        let made = || -> windows::core::Result<BlendCode> {
            let vs = super::compile(BLEND_SOURCE, s!("vs"), s!("vs_5_1"))?;
            let ps = super::compile(BLEND_SOURCE, s!("ps"), s!("ps_5_1"))?;
            // SAFETY: the root signature is inside the shader.
            let root = unsafe { host.device.CreateRootSignature(0, &vs)? };
            Ok(BlendCode { root, vs, ps })
        };
        made().inspect_err(|e| tracing::warn!(error = %e, "the panel is copied, not blended")).ok()
    })
    .as_ref()
}

/// The blending pass for the format `format` of what it is drawn on.
fn blend_pipeline(host: &Host, code: &BlendCode, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
    let bytecode = |b: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() };
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer, valid through the call.
        pRootSignature: unsafe { std::mem::transmute_copy(&code.root) },
        VS: bytecode(&code.vs),
        PS: bytecode(&code.ps),
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            ..Default::default()
        },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    desc.RTVFormats[0] = format;
    desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D12_BLEND_SRC_ALPHA,
        DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D12_BLEND_OP_ADD,
        SrcBlendAlpha: D3D12_BLEND_ZERO,
        DestBlendAlpha: D3D12_BLEND_ONE,
        BlendOpAlpha: D3D12_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
        ..Default::default()
    };
    // SAFETY: a complete description.
    unsafe { host.device.CreateGraphicsPipelineState(&desc) }
        .inspect_err(|e| tracing::warn!(error = %e, ?format, "the panel is copied, not blended"))
        .ok()
}

/// The full box's dots as R8G8B8A8 words with their opacity: the text and
/// the dots next to it solid, the rest of the box [`BOX_OPACITY`].
fn painted_blend(rows: &[Row], scale: u32, pitch: usize) -> Vec<u8> {
    let (width, height) = dots();
    let picture = drawn(rows);
    let Some(colours) = colours(DXGI_FORMAT_R8G8B8A8_UNORM) else {
        return vec![0; pitch * (height * scale) as usize];
    };
    let ink = |x: i64, y: i64| {
        x >= 0 && y >= 0 && x < i64::from(width) && y < i64::from(height) && picture[(y as u32 * width + x as u32) as usize] != BOX
    };
    let mut out = vec![0u8; pitch * (height * scale) as usize];
    for y in 0..height {
        let top = pitch * (y * scale) as usize;
        for x in 0..width {
            let dot = picture[(y * width + x) as usize];
            let (xi, yi) = (i64::from(x), i64::from(y));
            let solid = dot != BOX || (-1..=1).any(|dy| (-1..=1).any(|dx| ink(xi + dx, yi + dy)));
            let mut colour = [0u8; 4];
            colour.copy_from_slice(&colours[usize::from(dot)][..4]);
            colour[3] = if solid { 255 } else { BOX_OPACITY };
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * 4;
                out[at..at + 4].copy_from_slice(&colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PANEL"))
}

fn compact() -> bool {
    static COMPACT: OnceLock<bool> = OnceLock::new();
    // (`VICTORY_PANEL=compact` too, as the launcher asks for it.)
    *COMPACT.get_or_init(|| {
        ["VICTORY_PANEL_STYLE", "VICTORY_PANEL"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|v| v == "compact"))
    })
}

/// Whether it is shown now.
fn shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(asked()))
}

static KEYS: std::sync::Mutex<Option<&str>> = std::sync::Mutex::new(None);

/// The key layout in use (keyboard and mouse play), for the panel's last line.
pub fn panel_keys(layout: &'static str) {
    *KEYS.lock().unwrap_or_else(|e| e.into_inner()) = Some(layout);
}

/// The last line with the key layout in place of the PC's memory, which a
/// row above has too; the build stays.
fn with_keys(last: &str, layout: &str) -> String {
    let build = last.split_once(" - ").map_or(last, |(_, build)| build);
    format!("KEYS {layout} - {build}").chars().take(COLUMNS as usize).collect()
}

/// F3 was pressed since the last call, with one of our windows in front.
fn pressed() -> bool {
    static DOWN: AtomicBool = AtomicBool::new(false);
    key_pressed(VK_F3, &DOWN)
}

/// The box's size in dots.
const fn dots() -> (u32, u32) {
    (COLUMNS * CELL.0 + 2 * RIM, HEAD + (PAIRS + NOTES) * CELL.1 + RULE + 2 * RIM)
}

/// The box's size in pixels, a dot being `scale` of them each way.
const fn size(scale: u32) -> (u32, u32) {
    (dots().0 * scale, dots().1 * scale)
}

const fn compact_dots() -> (u32, u32) {
    (COMPACT_COLUMNS * CELL.0 + 2 * RIM, COMPACT_ROWS * CELL.1 + 2 * RIM)
}

fn panel_size(scale: u32, compact: bool) -> (u32, u32) {
    if compact {
        let (width, height) = compact_dots();
        (width * scale, height * scale)
    } else {
        size(scale)
    }
}

/// Pixels to a dot for a picture that high: 2 at 1440 lines and at 1080, 3 at 2160 (4 took a
/// third more of the picture there than at 1440).
fn scale(height: u32) -> u32 {
    ((height + 360) / 720).max(1)
}

/// What the box takes of a picture that high, in pixels.
pub(super) fn taken(height: u32) -> (u32, u32) {
    panel_size(scale(height), compact())
}

/// A row of the box.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Row {
    /// The rate of the frames the title renders and of those displayed
    /// (with frame generation's), both large, each with its name.
    Head(String, String),
    /// A name (dim, left) and its value (right).
    Pair(String, String),
    Rule,
    /// A line of the PC's own (dim).
    Note(String),
}

/// The dots of the box, a colour each ([`SHADES`]), row by row.
fn drawn(rows: &[Row]) -> Vec<u8> {
    let (width, height) = dots();
    let mut out = vec![BOX; (width * height) as usize];
    let mut put = |text: &str, x: u32, y: u32, k: u32, colour: u8| {
        put(&mut out, (width, height), RIM, text, (x, y), k, colour);
    };
    let wide = |text: &str, k: u32| (text.len() as u32 * CELL.0).saturating_sub(1) * k;
    let right = |text: &str| (width - RIM).saturating_sub(wide(text, 1)).max(RIM);
    let mut y = RIM;
    for row in rows {
        match row {
            Row::Head(rendered, shown) => {
                // On the large digits' foot.
                let foot = y + 2 * GLYPH.1 - GLYPH.1;
                put(rendered, RIM, y, 2, RATE);
                let after = RIM + wide(rendered, 2) + CELL.0;
                put(RENDERED, after, foot, 1, NAME);
                let fg = after + wide(RENDERED, 1) + 2 * CELL.0;
                put(shown, fg, y, 2, RATE);
                put(DISPLAYED, fg + wide(shown, 2) + CELL.0, foot, 1, NAME);
                y += HEAD;
            }
            Row::Pair(name, value) => {
                put(name, RIM, y, 1, NAME);
                put(value, right(value), y, 1, VALUE);
                y += CELL.1;
            }
            Row::Rule => {
                y += RULE;
            }
            Row::Note(text) => {
                put(text, RIM, y, 1, NAME);
                y += CELL.1;
            }
        }
    }
    // The rule's line, where there is one.
    let mut y = RIM;
    for row in rows {
        match row {
            Row::Head(..) => y += HEAD,
            Row::Rule => {
                for x in RIM..width - RIM {
                    out[((y + 1) * width + x) as usize] = NAME;
                }
                y += RULE;
            }
            _ => y += CELL.1,
        }
    }
    out
}

/// The box as rows of `pitch` bytes.
fn painted(rows: &[Row], scale: u32, colours: &[Vec<u8>; 4], pitch: usize) -> Vec<u8> {
    expanded(&drawn(rows), dots(), scale, colours, pitch)
}

/// A transparent dot is omitted from the copies onto the title's picture.
fn compact_picture(lines: &[String; 2]) -> (Vec<u8>, Vec<D3D12_BOX>) {
    let (width, height) = compact_dots();
    let mut ink = vec![false; (width * height) as usize];
    for (line, text) in lines.iter().enumerate() {
        for (i, c) in text.bytes().take(COMPACT_COLUMNS as usize).enumerate() {
            for (gy, bits) in glyph(c.to_ascii_uppercase()).iter().enumerate() {
                for gx in 0..GLYPH.0 {
                    if (bits >> (GLYPH.0 - 1 - gx)) & 1 != 0 {
                        let x = RIM + i as u32 * CELL.0 + gx;
                        let y = RIM + line as u32 * CELL.1 + gy as u32;
                        ink[(y * width + x) as usize] = true;
                    }
                }
            }
        }
    }
    let mut picture = vec![0u8; ink.len()];
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let at = (y * width + x) as usize;
            if ink[at] {
                picture[at] = VALUE + 1;
            } else if (-1i32..=1).any(|dy| (-1i32..=1).any(|dx| {
                ink[((y as i32 + dy) as u32 * width + (x as i32 + dx) as u32) as usize]
            })) {
                picture[at] = BOX + 1;
            }
        }
    }
    let mut rectangles: Vec<D3D12_BOX> = Vec::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            if picture[(y * width + x) as usize] == 0 {
                x += 1;
                continue;
            }
            let left = x;
            while x < width && picture[(y * width + x) as usize] != 0 {
                x += 1;
            }
            if let Some(rect) = rectangles.iter_mut().rev().find(|r| r.bottom == y && r.left == left && r.right == x) {
                rect.bottom += 1;
            } else {
                rectangles.push(D3D12_BOX { left, top: y, right: x, bottom: y + 1, front: 0, back: 1 });
            }
        }
    }
    (picture, rectangles)
}

fn painted_compact(lines: &[String; 2], scale: u32, colours: &[Vec<u8>; 4], pitch: usize) -> (Vec<u8>, Vec<D3D12_BOX>) {
    let (width, height) = compact_dots();
    let (picture, mut rectangles) = compact_picture(lines);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * (height * scale) as usize];
    for y in 0..height {
        let top = pitch * (y * scale) as usize;
        for x in 0..width {
            let dot = picture[(y * width + x) as usize];
            if dot == 0 {
                continue;
            }
            let colour = &colours[usize::from(dot - 1)];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    for rect in &mut rectangles {
        rect.left *= scale;
        rect.right *= scale;
        rect.top *= scale;
        rect.bottom *= scale;
    }
    (out, rectangles)
}

/// The counters read for it. They grow, and go back to 0 with the frame-rate
/// line (right behind a look of ours).
#[derive(Clone, Copy, Default)]
struct Counters([u64; COUNTERS]);

const COUNTERS: usize = 12;

impl Counters {
    fn now() -> Counters {
        use super::{CARD_CLOCK_US, PREPARING};
        let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        Counters([
            super::worked(),
            get(&CARD_CLOCK_US[0]),
            get(&CARD_CLOCK_US[1]),
            get(&CARD_CLOCK_US[2]),
            get(&PREPARING[3]),
            // (No copies back of title memory on this base.)
            0,
            0,
            get(&crate::shadow::CARD_STATS[0]),
            crate::draw::dropped_now(),
            0,
            crate::draw::drawn(),
            // (Frames shown: [`shown_fps`].)
            0,
        ])
    }

    /// What came since `before`, per frame.
    fn since(self, before: Counters, frames: f64) -> [f64; COUNTERS] {
        let mut out = [0.0; COUNTERS];
        for (i, out) in out.iter_mut().enumerate() {
            let (was, is) = (before.0[i], self.0[i]);
            *out = if is >= was { is - was } else { is } as f64 / frames;
        }
        out
    }
}

/// The rates of the last 30 seconds, for [`text`].
#[derive(Default)]
struct Rates(std::collections::VecDeque<f64>);

impl Rates {
    /// Notes `rate` (one every [`EVERY`]); the highest, lowest and mean of
    /// the last 30 s.
    fn note(&mut self, rate: f64) -> (f64, f64, f64) {
        let most = (30_000 / EVERY.as_millis()) as usize;
        if self.0.len() == most {
            self.0.pop_front();
        }
        self.0.push_back(rate);
        let high = self.0.iter().copied().fold(0.0, f64::max);
        let low = self.0.iter().copied().fold(f64::INFINITY, f64::min);
        (high, low, self.0.iter().sum::<f64>() / self.0.len() as f64)
    }
}

/// The share of all processors busy since the last call, in percent.
fn processors_busy(last: &mut [u64; 2]) -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: plain data the call fills in.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return 0.0;
    }
    let of = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    // (The kernel's time holds the idle time.)
    let now = [of(idle), of(kernel) + of(user)];
    let (was, all) = (now[0].saturating_sub(last[0]), now[1].saturating_sub(last[1]));
    *last = now;
    if all == 0 { 0.0 } else { 100.0 * (1.0 - was as f64 / all as f64).clamp(0.0, 1.0) }
}

/// The PC's own lines: its processor, its card, its memory and this build.
fn pc(host: &Host) -> &'static [String; 3] {
    static PC: std::sync::OnceLock<[String; 3]> = std::sync::OnceLock::new();
    PC.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
        use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let mut name = [0u16; 128];
        let mut bytes = size_of_val(&name) as u32;
        // SAFETY: NUL-terminated names and a buffer of `bytes` bytes.
        let read = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                wide("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0").as_ptr(),
                wide("ProcessorNameString").as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                name.as_mut_ptr().cast(),
                &mut bytes,
            )
        } == 0;
        let tidy = |s: String| s.trim_end_matches('\0').split(" (").next().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        let processor = if read { tidy(String::from_utf16_lossy(&name)) } else { String::new() };
        // SAFETY: plain DXGI queries.
        let card = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .and_then(|a| a.GetDesc1())
        }
        .map_or(String::new(), |d| tidy(String::from_utf16_lossy(&d.Description)));
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        unsafe { GlobalMemoryStatusEx(&mut m) };
        let gb = (m.ullTotalPhys as f64 / (1u64 << 30) as f64).round();
        let fit = |s: String| s.chars().take(COLUMNS as usize).collect::<String>();
        [
            fit(processor),
            fit(card),
            fit(format!("{gb:.0} GB RAM - BUILD {} T{}", env!("CARGO_PKG_VERSION"), victory_shader::TRANSLATOR_VERSION)),
        ]
    })
}

/// The PC's memory in use and in all, in bytes.
fn pc_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullTotalPhys.saturating_sub(m.ullAvailPhys), m.ullTotalPhys)
}

/// This process's working set and committed bytes.
fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The rows. `c`: [`Counters`] per frame, `ms` a real frame's time; `rates`
/// the last 30 s (high, low, mean) of the rate shown, `busy` the processors'
/// share. Only the rate on the screen is shown (with frame generation's
/// frames, where it runs): the log has the real one beside it, as before.
fn text(c: &[f64; COUNTERS], ms: f64, rates: [(f64, f64, f64); 2], busy: f64, host: &Host) -> Vec<Row> {
    let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    let (_, private) = process_memory();
    let [budget, used, ..] = host.video_memory().unwrap_or_default();
    let (pc_used, pc_all) = pc_memory();
    let idle = (c[1] / 1e3).min(ms);
    let shown = shown_fps(ms);
    let pair = |name: &str, value: String| Row::Pair(name.to_owned(), value);
    let mut rows = vec![
        Row::Head(format!("{:.0}", 1e3 / ms.max(0.001)), format!("{shown:.0}")),
        pair("UPSCALER", upscaler()),
        pair("FRAME GEN", (if crate::framegen::enabled() { "FSR FG ON" } else { "OFF" }).to_owned()),
        pair("FRAME TIME", format!("{ms:.1} MS")),
        // Rendered / displayed.
        pair("30 S HIGH", format!("{:.1} / {:.1}", rates[0].0, rates[1].0)),
        pair("30 S LOW", format!("{:.1} / {:.1}", rates[0].1, rates[1].1)),
        pair("30 S AVG", format!("{:.1} / {:.1}", rates[0].2, rates[1].2)),
        pair("DRAWS", format!("{:.0} / FRAME", c[10])),
        pair("FRAME CPU / GPU", format!("{:.1} / {:.1} MS", c[0] / 1e3, ms - idle)),
        pair("CPU", format!("{busy:.0}%")),
        pair("GPU", format!("{:.0}%", 100.0 * (ms - idle) / ms.max(0.001))),
        pair("RAM", format!("{:.1} GB - {:.1} / {:.0} GB", gb(private), gb(pc_used), gb(pc_all))),
        pair("VRAM", format!("{:.1} / {:.1} GB", gb(used), gb(budget))),
        Row::Rule,
    ];
    rows.extend(pc(host).iter().cloned().map(Row::Note));
    if let Some(layout) = *KEYS.lock().unwrap_or_else(|e| e.into_inner())
        && let Some(Row::Note(last)) = rows.last_mut()
    {
        *last = with_keys(last, layout);
    }
    rows
}

/// The names by the two large rates.
const RENDERED: &str = "RENDERED";
const DISPLAYED: &str = "DISPLAYED";

/// The upscaler, short: the host's FidelityFX by its version and the
/// render scale's preset ("FSR 4.1 QUALITY"), or the title's own.
fn upscaler() -> String {
    let Some((provider, render, output)) = crate::external::host_upscaler() else {
        return "THE TITLES OWN".into();
    };
    let scale = f64::from(render[1]) / f64::from(output[1].max(1));
    // "4.1.1 *": major and minor.
    let version: String = provider.split(['.', ' ']).filter(|p| !p.is_empty()).take(2).collect::<Vec<_>>().join(".");
    format!("FSR {version} {}", preset(Some(scale)))
}

/// FidelityFX's name for a render scale (render size over output size).
fn preset(scale: Option<f64>) -> String {
    let Some(scale) = scale else {
        return "NATIVE AA".into();
    };
    let named = [(1.0, "NATIVE AA"), (1.0 / 1.3, "ULTRA QUALITY"), (1.0 / 1.5, "QUALITY"), (1.0 / 1.7, "BALANCED"), (0.5, "PERFORMANCE"), (1.0 / 3.0, "ULTRA PERF")];
    named
        .iter()
        .find(|(s, _)| (s - scale).abs() < 0.02)
        .map_or_else(|| format!("{scale:.2}X"), |(_, name)| (*name).to_owned())
}

/// The frame rate on the screen: `shown` frames a real frame of `ms` (with
/// frame generation's), or the real one without them.
/// Pictures shown a second: with frame generation generating, its rate of
/// real and generated; else the real rate (a real frame's `ms`).
fn shown_fps(ms: f64) -> f64 {
    crate::framegen::shown_rate().map_or(1e3 / ms.max(0.001), f64::from)
}

/// The buffers of a box that size and format.
struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    /// The upload written last.
    turn: usize,
    /// It is not in the card's buffer yet.
    fresh: bool,
    /// `card` has already been copied into once and now sits in `COPY_SOURCE`.
    uploaded: bool,
    rectangles: Vec<D3D12_BOX>,
    /// The full box blended: a view of `card` and the pass for the format
    /// drawn on (none: copied as it is).
    blend: Option<(ID3D12DescriptorHeap, ID3D12PipelineState)>,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = panel_size(scale, compact());
        let blend_code = if compact() { None } else { blend_code(host) };
        let pso = blend_code.and_then(|code| blend_pipeline(host, code, format));
        // (Blended, the words are R8G8B8A8 whatever the format drawn on.)
        let bytes_per = if pso.is_some() { 4 } else { colours(format)?[0].len() as u32 };
        let pitch = (width * bytes_per).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let card = card_buffer(host, bytes)?;
        let blend = pso.and_then(|pso| {
            // SAFETY: plain object creation; a view of a live buffer.
            unsafe {
                let heap: ID3D12DescriptorHeap = host
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .ok()?;
                host.device.CreateShaderResourceView(
                    Some(&card),
                    Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: 0,
                                NumElements: (bytes / 4) as u32,
                                StructureByteStride: 0,
                                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            },
                        },
                    }),
                    heap.GetCPUDescriptorHandleForHeapStart(),
                );
                Some((heap, pso))
            }
        });
        Some(Buffers { format, scale, pitch, uploads, card, turn: 0, fresh: false, uploaded: false, rectangles: Vec::new(), blend })
    }

    fn write(&mut self, lines: &[Row], compact_lines: &[String; 2]) {
        let Some(colours) = colours(self.format) else { return };
        let picture = if compact() {
            let (picture, rectangles) = painted_compact(compact_lines, self.scale, &colours, self.pitch as usize);
            self.rectangles = rectangles;
            picture
        } else if self.blend.is_some() {
            painted_blend(lines, self.scale, self.pitch as usize)
        } else {
            painted(lines, self.scale, &colours, self.pitch as usize)
        };
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read a second or more ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }
}

/// The panel of a presenter.
pub(super) struct Panel {
    since: Instant,
    frames: u32,
    last: Instant,
    before: Counters,
    /// Real frames' rates and those shown with frame generation's.
    rates: [Rates; 2],
    busy: [u64; 2],
    lines: Vec<Row>,
    compact_lines: [String; 2],
    changed: bool,
    buffers: Option<Buffers>,
    failed: bool,
}

impl Panel {
    pub(super) fn new() -> Panel {
        let now = Instant::now();
        Panel {
            since: now,
            frames: 0,
            last: now,
            before: Counters::default(),
            rates: [Rates::default(), Rates::default()],
            busy: [0; 2],
            lines: Vec::new(),
            compact_lines: [String::new(), String::new()],
            changed: false,
            buffers: None,
            failed: false,
        }
    }

    /// A frame was presented; `line`: the counters go back to 0 right behind
    /// this call. (Not shown it asks for the key's state and no more.)
    pub(super) fn frame(&mut self, line: bool) {
        if pressed() {
            shown().fetch_xor(true, Ordering::Relaxed);
        }
        if !shown().load(Ordering::Relaxed) {
            self.frames = 0;
            return;
        }
        let now = Instant::now();
        if self.frames == 0 && now - self.last > 2 * EVERY {
            // (Shown from here on.)
            (self.since, self.last, self.before) = (now, now, Counters::now());
            self.frames = 0;
        }
        self.frames += 1;
        self.last = now;
        let elapsed = now - self.since;
        if elapsed < EVERY && !(line && elapsed * 2 >= EVERY) {
            return;
        }
        let Some(host) = super::host() else { return };
        let frames = f64::from(self.frames);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        self.before = counters;
        let ms = elapsed.as_secs_f64() * 1e3 / frames;
        self.compact_lines = [format!("FPS {:.1}", 1e3 / ms.max(0.001)), format!("MS {ms:.1}")];
        let rates = [self.rates[0].note(1e3 / ms.max(0.001)), self.rates[1].note(shown_fps(ms))];
        let busy = processors_busy(&mut self.busy);
        self.lines = text(&c, ms, rates, busy, host);
        self.changed = true;
        (self.since, self.frames) = (now, 0);
    }

    /// Records the copy of the box onto `back`, a buffer of the swap chain of
    /// that size and format in the state to be copied into (with frame
    /// generation's interface plane, the host gives that plane: the box goes
    /// on it). `_frame`: the title's frame, beside the window with black bars.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        _frame: (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if !shown().load(Ordering::Relaxed) || self.lines.is_empty() {
            return;
        }
        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let changed = std::mem::take(&mut self.changed);
        if !self.failed {
            self.failed = !Self::onto(&mut self.buffers, &self.lines, &self.compact_lines, changed, host, list, back, (width, height), format);
        }
    }

    /// The box onto `back` from `buffers` (made and filled as needed); false
    /// if they could not be made.
    #[allow(clippy::too_many_arguments)]
    fn onto(
        buffers: &mut Option<Buffers>,
        lines: &[Row],
        compact_lines: &[String; 2],
        mut changed: bool,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) -> bool {
        let scale = scale(height);
        if buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            // (What the card may still read stays: a picture's size changes once or twice in a run.)
            std::mem::forget(buffers.take());
            *buffers = Buffers::new(host, format, scale);
            changed = true;
        }
        let Some(buffers) = buffers else { return false };
        if changed {
            buffers.write(lines, compact_lines);
        }
        let (w, h) = panel_size(scale, compact());
        let list = &list.list;
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                if buffers.uploaded {
                    list.ResourceBarrier(&[transition(
                        &buffers.card,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                list.ResourceBarrier(&[transition(
                    &buffers.card,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                buffers.uploaded = true;
            }
            if compact() {
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&buffers.card),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: buffers.pitch,
                            },
                        },
                    },
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(back),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                for rect in &buffers.rectangles {
                    let clipped = D3D12_BOX {
                        right: rect.right.min(width),
                        bottom: rect.bottom.min(height),
                        ..*rect
                    };
                    if clipped.left < clipped.right && clipped.top < clipped.bottom {
                        list.CopyTextureRegion(&to, clipped.left, clipped.top, 0, &from, Some(&clipped));
                    }
                }
            } else if let Some((heap, pso)) = &buffers.blend
                && (back.GetDesc().Flags & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET) == D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
            {
                // Drawn with blending over what is there: the back buffer
                // (or the interface plane) as a render target meanwhile.
                let shader = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                list.ResourceBarrier(&[
                    transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, shader),
                ]);
                let rtv = host.rtv(
                    Some(back),
                    Some(&D3D12_RENDER_TARGET_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    }),
                );
                let code = blend_code(host).expect("made with the pass");
                list.OMSetRenderTargets(1, Some(&rtv), false, None);
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetGraphicsRootSignature(&code.root);
                list.SetPipelineState(pso);
                list.SetGraphicsRoot32BitConstant(0, buffers.pitch / 4, 0);
                list.SetGraphicsRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
                list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                let (right, bottom) = (w.min(width), h.min(height));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: w as f32,
                    Height: h as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                    left: 0,
                    top: 0,
                    right: right as i32,
                    bottom: bottom as i32,
                }]);
                list.DrawInstanced(3, 1, 0, 0);
                list.ResourceBarrier(&[
                    transition(back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
                    transition(&buffers.card, shader, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
            } else {
                copy_box(list, &buffers.card, format, (w, h), buffers.pitch, back, (0, 0), (width, height));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::dots::{glyph, half};
    use super::*;

    /// Every character the lines use has its own picture, and no two look
    /// alike.
    #[test]
    fn characters_differ() {
        let used: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b"./-%:+ ,;'`~()[]<>=\\&*!?#_\"|").collect();
        for (i, a) in used.iter().enumerate() {
            assert_ne!(glyph(*a), glyph(0), "{} has a picture", *a as char);
            assert!(glyph(*a).iter().all(|row| row >> GLYPH.0 == 0));
            for b in &used[i + 1..] {
                assert_ne!(glyph(*a), glyph(*b), "{} {}", *a as char, *b as char);
            }
        }
    }

    #[test]
    fn a_dot_is_the_same_share_of_a_4k_picture_as_of_a_1440p_one() {
        assert_eq!([480, 720, 1080, 1440, 2160].map(scale), [1, 1, 2, 2, 3]);
        let share = |height: u32| f64::from(taken(height).1) / f64::from(height);
        assert!((share(2160) - share(1440)).abs() < 0.01, "{} against {}", share(2160), share(1440));
    }

    #[test]
    fn the_key_layout_keeps_the_build_on_the_last_line() {
        assert_eq!(with_keys("32 GB RAM - BUILD 1 T2", "on foot"), "KEYS on foot - BUILD 1 T2");
        assert!(with_keys(&"x".repeat(99), "vehicle").len() <= COLUMNS as usize);
    }

    fn rows() -> Vec<Row> {
        let mut rows = vec![Row::Head("48".into(), "96".into())];
        rows.extend((0..PAIRS).map(|i| Row::Pair(format!("NAME {i}"), "1.0 FPS".into())));
        rows.push(Row::Rule);
        rows.extend((0..NOTES).map(|_| Row::Note("a processor".into())));
        rows
    }

    /// The rate is large and in its own colour at the upper left, names dim
    /// at the left, values at the right edge, the rule a line, and nothing
    /// is drawn into the rim.
    /// The render scales FidelityFX names, by name; others by number.
    #[test]
    fn render_scales_are_named_as_fidelityfx_names_them() {
        assert_eq!(preset(Some(0.6667)), "QUALITY");
        assert_eq!(preset(Some(0.5)), "PERFORMANCE");
        assert_eq!(preset(Some(0.588)), "BALANCED");
        assert_eq!(preset(None), "NATIVE AA");
        assert_eq!(preset(Some(0.8)), "0.80X");
    }

    #[test]
    fn the_rows_are_drawn_where_they_belong() {
        let (width, height) = dots();
        let picture = drawn(&rows());
        assert_eq!(picture.len(), (width * height) as usize);
        let at = |x: u32, y: u32| picture[(y * width + x) as usize];
        // The rim.
        assert!((0..width).all(|x| at(x, 0) == BOX && at(x, height - 1) == BOX));
        assert!((0..height).all(|y| at(0, y) == BOX && at(width - 1, y) == BOX));
        // "4" at twice the size: its upper right stroke, two dots a dot.
        assert_eq!(at(RIM + 3 * 2, RIM), RATE);
        assert_eq!(at(RIM + 3 * 2 + 1, RIM + 1), RATE);
        // The rate with frame generation's, as large and in the same colour,
        // after "REAL": none of it before that.
        let fg = RIM + (2 * CELL.0 - 1) * 2 + CELL.0 + (RENDERED.len() as u32 * CELL.0 - 1) + 2 * CELL.0;
        assert!((RIM..RIM + HEAD).any(|y| (fg..fg + (2 * CELL.0 - 1) * 2).any(|x| at(x, y) == RATE)));
        assert!((RIM..RIM + HEAD).all(|y| ((2 * CELL.0) * 2 + RIM..fg).all(|x| at(x, y) != RATE)));
        // No other row has the rate's colour.
        assert!((RIM + HEAD..height).all(|y| (0..width).all(|x| at(x, y) != RATE)));
        // The first pair: "N" dim at the left, "S" of FPS ends at the right edge.
        let y = RIM + HEAD;
        assert_eq!(at(RIM, y), NAME);
        assert!((y..y + GLYPH.1).any(|y| at(width - RIM - 1, y) == VALUE));
        // The rule's line.
        let rule = RIM + HEAD + PAIRS * CELL.1 + 1;
        assert!((RIM..width - RIM).all(|x| at(x, rule) == NAME));
    }

    #[test]
    fn a_box_is_painted() {
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT] {
            let colours = colours(format).unwrap();
            let bytes = colours[0].len();
            assert!(colours.iter().all(|c| c.len() == bytes));
            for scale in [1, 2, 4] {
                let (width, height) = size(scale);
                let pitch = (width as usize * bytes).next_multiple_of(256);
                let picture = painted(&rows(), scale, &colours, pitch);
                assert_eq!(picture.len(), pitch * height as usize);
                let at = |x: u32, y: u32| &picture[y as usize * pitch + x as usize * bytes..][..bytes];
                assert_eq!(at(0, 0), &colours[usize::from(BOX)][..]);
                // The rate's first dot, every pixel of it.
                assert_eq!(at((RIM + 6) * scale, RIM * scale), &colours[usize::from(RATE)][..]);
                assert_eq!(at((RIM + 6) * scale + scale - 1, RIM * scale + scale - 1), &colours[usize::from(RATE)][..]);
            }
        }
        // Red is red in both byte orders.
        assert_eq!(colours(DXGI_FORMAT_R8G8B8A8_UNORM).unwrap()[3][0], colours(DXGI_FORMAT_B8G8R8A8_UNORM).unwrap()[3][2]);
        assert_eq!((half(1.0), half(0.5), half(0.0)), (0x3C00, 0x3800, 0));
    }

    #[test]
    fn compact_copies_only_outlined_text() {
        let lines = ["FPS 16.7".to_owned(), "MS 60.1".to_owned()];
        let (width, height) = compact_dots();
        let (picture, rectangles) = compact_picture(&lines);
        assert!(picture.contains(&(VALUE + 1)));
        assert!(picture.contains(&(BOX + 1)));
        assert_eq!(picture[0], 0);
        let mut covered = vec![0u8; picture.len()];
        for rect in &rectangles {
            assert!(rect.left < rect.right && rect.right <= width);
            assert!(rect.top < rect.bottom && rect.bottom <= height);
            for y in rect.top..rect.bottom {
                for x in rect.left..rect.right {
                    covered[(y * width + x) as usize] += 1;
                }
            }
        }
        for (dot, count) in picture.iter().zip(covered) {
            assert_eq!(count, u8::from(*dot != 0));
        }
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT] {
            let colours = colours(format).unwrap();
            let bytes = colours[0].len();
            let scale = 2;
            let pitch = (width as usize * scale as usize * bytes).next_multiple_of(256);
            let (painted, scaled) = painted_compact(&lines, scale, &colours, pitch);
            for (i, dot) in picture.iter().enumerate().filter(|(_, dot)| **dot != 0) {
                let x = i % width as usize * scale as usize;
                let y = i / width as usize * scale as usize;
                assert_eq!(&painted[y * pitch + x * bytes..][..bytes], &colours[usize::from(*dot - 1)]);
            }
            assert_eq!(scaled.len(), rectangles.len());
            assert!(scaled.iter().zip(&rectangles).all(|(a, b)| a.left == b.left * scale
                && a.right == b.right * scale && a.top == b.top * scale && a.bottom == b.bottom * scale));
        }
    }

    #[test]
    fn the_last_thirty_seconds_are_kept() {
        let mut rates = Rates::default();
        assert_eq!(rates.note(40.0), (40.0, 40.0, 40.0));
        assert_eq!(rates.note(20.0), (40.0, 20.0, 30.0));
        for _ in 0..60 {
            rates.note(50.0);
        }
        assert_eq!(rates.note(50.0), (50.0, 50.0, 50.0));
    }

    #[test]
    fn without_frame_generation_the_shown_rate_is_the_real_one() {
        assert_eq!(shown_fps(40.0), 25.0);
    }

    #[test]
    fn counters_that_went_back_to_nothing_count_from_there() {
        let (mut a, mut b) = (Counters::default(), Counters::default());
        (a.0[0], b.0[0]) = (10, 30);
        (a.0[1], b.0[1]) = (50, 20);
        let c = b.since(a, 10.0);
        assert_eq!((c[0], c[1]), (2.0, 2.0));
    }
}
