//! The title's upscaler inputs read back whole and summarized
//! (`VICTORY_FFX_LOG=1`), to say why its upscaling ghosts: at every 600th
//! upscale dispatch (and the firsts) the motion vectors and the depth are
//! held until the frame's present (at the dispatch the frame may still be
//! recorded; they are read as they stand at the frame's end), then read back whole and summarized — per component the
//! least and the most, the share of texels with no value, and the
//! magnitudes' buckets. If the statistics are of an empty or a one-valued
//! field, the inputs the upscaler gets are broken (a fault of ours); if
//! they live, the ghosting is the title's own upscaling.

use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::object::Object;

/// One dispatch's input, held to the present.
struct Held {
    what: &'static str,
    n: u64,
    copy: std::sync::Arc<crate::resource::HostTexture>,
}

static HELD: std::sync::Mutex<Vec<Held>> = std::sync::Mutex::new(Vec::new());

/// Whether something is held for this frame's present.
pub fn pending() -> bool {
    !HELD.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// From the FidelityFX interpose, with the dispatch's 7 resources
/// (colour, depth, motion vectors, exposure, reactive, transparency,
/// output): holds the reprojection's inputs, the depth and the motion
/// vectors, to read at the present. Every 600th dispatch, and the firsts.
/// Only in builds with diagnostics (which drain them at the present).
pub fn held_dispatch(resources: [*const Object; 7]) {
    if !cfg!(feature = "diagnostics") {
        return;
    }
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, Relaxed);
    if n % 600 != 0 && n > 2 {
        return;
    }
    let Ok(mut held) = HELD.lock() else { return };
    for (what, at) in [("motion vectors", resources[2]), ("depth", resources[1])] {
        if at.is_null() {
            tracing::info!(n, what, "upscaler input: absent");
            continue;
        }
        match crate::resource::host_copy(at) {
            Some(copy) => held.push(Held { what, n, copy }),
            None => tracing::info!(n, what, "upscaler input: no host copy"),
        }
    }
}

/// At the present, after the frame's submissions have run: reads back what
/// [`held_dispatch`] held and summarizes it.
pub fn drain(frame: u64) {
    let held = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(host) = crate::host::host() else { return };
    for h in held {
        read_one(&host, frame, h);
    }
}

fn read_one(host: &crate::host::Host, frame: u64, h: Held) {
    let started = std::time::Instant::now();
    let texture = &h.copy.texture;
    // SAFETY: a live texture.
    let d = unsafe { texture.GetDesc() };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.SampleDesc.Count > 1 {
        tracing::info!(
            n = h.n,
            what = h.what,
            dimension = d.Dimension.0,
            samples = d.SampleDesc.Count,
            "upscaler input not read back: not a plain 2D texture"
        );
        return;
    }
    let Ok(list) = host.new_list() else { return };
    let state = D3D12_RESOURCE_STATES(crate::host::legal_state(texture, h.copy.state.load(Relaxed)) as i32);
    let copy_state = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: an open list of ours and a live texture.
    let read = unsafe {
        if state != copy_state {
            list.list.ResourceBarrier(&[crate::host::transition(texture, state, copy_state)]);
        }
        let read = crate::capture::read_back(&host.device, &list.list, texture);
        if state != copy_state {
            list.list.ResourceBarrier(&[crate::host::transition(texture, copy_state, state)]);
        }
        read
    };
    list.close();
    host.execute(&[&list]);
    let Some((buffer, footprint)) = read else {
        tracing::info!(n = h.n, what = h.what, "upscaler input not read back: copy");
        return;
    };
    summarize(h, &buffer, &footprint, frame, started);
}

/// Per component the least and the most; how many texels had no value at
/// all; how many carry the title's marker for a texel without geometry
/// (a vector a thousand pixels long or more); of the pairs of neighbours
/// in a row without the marker, how many have vectors within a quarter
/// pixel of each other's (a field of real motion is smooth within
/// objects); and the magnitudes' buckets (0, then up to 0.5, 1, 2, 4, 8,
/// 16, past 16).
#[derive(Clone, Copy)]
struct Stats {
    least: [f32; 4],
    most: [f32; 4],
    empty: u64,
    marker: u64,
    pairs: u64,
    agree: u64,
    texels: u64,
    buckets: [u64; 8],
}

fn scan(
    rows: &[u8],
    w: usize,
    h: usize,
    pitch: usize,
    bytes: usize,
    texel: impl Fn(&[u8]) -> [f32; 4],
) -> Option<Stats> {
    let mut s = Stats {
        least: [f32::INFINITY; 4],
        most: [f32::NEG_INFINITY; 4],
        empty: 0,
        marker: 0,
        pairs: 0,
        agree: 0,
        texels: 0,
        buckets: [0; 8],
    };
    let magnitude = |v: [f32; 4]| (v[0] * v[0] + v[1] * v[1]).sqrt();
    for y in 0..h {
        let row = &rows[y * pitch..];
        let mut before = [0.0; 4];
        for x in 0..w {
            if x * bytes + bytes > row.len() {
                return None;
            }
            let value = texel(&row[x * bytes..]);
            if value.iter().all(|v| *v == 0.0) {
                s.empty += 1;
            }
            for (c, v) in value.iter().enumerate() {
                s.least[c] = s.least[c].min(*v);
                s.most[c] = s.most[c].max(*v);
            }
            let length = magnitude(value);
            if length >= 1000.0 {
                s.marker += 1;
            }
            if x > 0 {
                let before_length = magnitude(before);
                if length < 1000.0 && before_length < 1000.0 {
                    s.pairs += 1;
                    if (value[0] - before[0]).abs() <= 0.25 && (value[1] - before[1]).abs() <= 0.25 {
                        s.agree += 1;
                    }
                }
            }
            before = value;
            let bucket = match length {
                m if m == 0.0 => 0,
                m if m <= 0.5 => 1,
                m if m <= 1.0 => 2,
                m if m <= 2.0 => 3,
                m if m <= 4.0 => 4,
                m if m <= 8.0 => 5,
                m if m <= 16.0 => 6,
                _ => 7,
            };
            s.buckets[bucket] += 1;
            s.texels += 1;
        }
    }
    Some(s)
}

/// An IEEE half, as f32.
fn half(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let man = u32::from(bits & 0x3ff);
    match (exp, man) {
        (0, 0) => f32::from_bits(sign),
        // A denormal half is `man * 2^-24` (the smallest normal is 2^-14).
        (0, man) => {
            let value = (man as f32) * 2.0f32.powi(-24);
            if sign != 0 {
                -value
            } else {
                value
            }
        }
        (31, _) => f32::from_bits(sign | 0x7f80_0000 | (man << 13)),
        (exp, man) => f32::from_bits(sign | ((exp + 112) << 23) | (man << 13)),
    }
}

fn summarize(
    h: Held,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    frame: u64,
    started: std::time::Instant,
) {
    let f = footprint.Footprint;
    let (w, hgt, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy ran (the list was executed and waited for); the
    // mapping spans the footprint's rows.
    unsafe {
        if w == 0 || hgt == 0 || buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * hgt);
        let read = match f.Format {
            DXGI_FORMAT_R16G16_FLOAT => scan(rows, w, hgt, pitch, 4, |p| {
                let x = half(u16::from_le_bytes(p[0..2].try_into().unwrap_or([0; 2])));
                let y = half(u16::from_le_bytes(p[2..4].try_into().unwrap_or([0; 2])));
                [x, y, 0.0, 0.0]
            }),
            DXGI_FORMAT_R16G16B16A16_FLOAT => scan(rows, w, hgt, pitch, 8, |p| {
                [
                    half(u16::from_le_bytes(p[0..2].try_into().unwrap_or([0; 2]))),
                    half(u16::from_le_bytes(p[2..4].try_into().unwrap_or([0; 2]))),
                    half(u16::from_le_bytes(p[4..6].try_into().unwrap_or([0; 2]))),
                    half(u16::from_le_bytes(p[6..8].try_into().unwrap_or([0; 2]))),
                ]
            }),
            DXGI_FORMAT_R32G32_FLOAT => scan(rows, w, hgt, pitch, 8, |p| {
                [
                    f32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4])),
                    f32::from_le_bytes(p[4..8].try_into().unwrap_or([0; 4])),
                    0.0,
                    0.0,
                ]
            }),
            DXGI_FORMAT_R16G16_UNORM => scan(rows, w, hgt, pitch, 4, |p| {
                [
                    u16::from_le_bytes(p[0..2].try_into().unwrap_or([0; 2])) as f32 / 65535.0,
                    u16::from_le_bytes(p[2..4].try_into().unwrap_or([0; 2])) as f32 / 65535.0,
                    0.0,
                    0.0,
                ]
            }),
            DXGI_FORMAT_R16G16_SNORM => scan(rows, w, hgt, pitch, 4, |p| {
                [
                    i16::from_le_bytes(p[0..2].try_into().unwrap_or([0; 2])) as f32 / 32767.0,
                    i16::from_le_bytes(p[2..4].try_into().unwrap_or([0; 2])) as f32 / 32767.0,
                    0.0,
                    0.0,
                ]
            }),
            DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_TYPELESS => scan(rows, w, hgt, pitch, 4, |p| {
                [f32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4])), 0.0, 0.0, 0.0]
            }),
            // A depth-stencil: the depth plane (24-bit unorm or 32-bit
            // unorm/float) and the stencil byte.
            DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
                scan(rows, w, hgt, pitch, 4, |p| {
                    let word = u32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4]));
                    [(word & 0xff_ffff) as f32 / 16777215.0, (word >> 24) as f32 / 255.0, 0.0, 0.0]
                })
            }
            DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
            | DXGI_FORMAT_X32_TYPELESS_G8X24_UINT => scan(rows, w, hgt, pitch, 8, |p| {
                [
                    f32::from_le_bytes(p[0..4].try_into().unwrap_or([0; 4])),
                    p[4] as f32 / 255.0,
                    0.0,
                    0.0,
                ]
            }),
            other => {
                tracing::info!(n = h.n, what = h.what, format = other.0, frame, "upscaler input not decoded: format");
                buffer.Unmap(0, None);
                return;
            }
        };
        buffer.Unmap(0, None);
        match read {
            Some(s) => {
                let components = match f.Format {
                    DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
                    DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_UNORM | DXGI_FORMAT_R16G16_SNORM
                    | DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R24G8_TYPELESS
                    | DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R32G8X24_TYPELESS
                    | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS | DXGI_FORMAT_X32_TYPELESS_G8X24_UINT => 2,
                    _ => 1,
                };
                tracing::info!(
                    n = h.n,
                    what = h.what,
                    format = f.Format.0,
                    w = f.Width,
                    h = f.Height,
                    texels = s.texels,
                    empty_share = format_args!("{:.4}", s.empty as f64 / s.texels.max(1) as f64),
                    marker = s.marker,
                    neighbours_agree = format_args!("{:.4}", s.agree as f64 / s.pairs.max(1) as f64),
                    least = format_args!("{:?}", &s.least[..components]),
                    most = format_args!("{:?}", &s.most[..components]),
                    buckets = ?s.buckets,
                    tiled = h.copy.tiled.is_some(),
                    ms = started.elapsed().as_millis() as u64,
                    "upscaler input read back (VICTORY_FFX_LOG)"
                );
            }
            None => tracing::info!(n = h.n, what = h.what, frame, "upscaler input not read back: row bound"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Halves as their values: zero, the normals, a denormal, the largest,
    /// infinities, and a quarter-pixel motion vector.
    #[test]
    fn halves_decode() {
        let cases: [(u16, f32); 11] = [
            (0x0000, 0.0),
            (0x8000, -0.0),
            (0x3c00, 1.0),
            (0xbc00, -1.0),
            (0x4200, 3.0),
            (0x0001, 2.0f32.powi(-24)),
            (0x8001, -2.0f32.powi(-24)),
            (0x7bff, 65504.0),
            (0x7c00, f32::INFINITY),
            (0x3400, 0.25),
            (0xb800, -0.5),
        ];
        for (bits, value) in cases {
            assert_eq!(half(bits).to_bits(), value.to_bits(), "{bits:#06x}");
        }
        assert!(half(0x7e00).is_nan());
    }

    /// A 2x1 field of halves: the least and the most of each component,
    /// one empty texel, and the magnitudes' buckets.
    /// A field of halves, three texels of 4 bytes a row of 16: the least
    /// and the most of each component, the marker's texels, the buckets,
    /// and which pairs of neighbours agree.
    #[test]
    fn a_field_is_summarized() {
        let rows: [u8; 32] = [
            0x00, 0xb8, 0x00, 0x00, 0x00, 0x42, 0x00, 0x42, 0x00, 0x42, 0x00, 0x42, 0, 0, 0, 0, // (-0.5, 0), (3, 3), (3, 3)
            0x00, 0x3c, 0x00, 0x3c, 0xe2, 0xf0, 0xe2, 0xf0, 0x00, 0x3c, 0x00, 0x3c, 0, 0, 0, 0, // (1, 1), the marker, (1, 1)
        ];
        let s = scan(&rows, 3, 2, 16, 4, |p| {
            [
                half(u16::from_le_bytes(p[0..2].try_into().unwrap())),
                half(u16::from_le_bytes(p[2..4].try_into().unwrap())),
                0.0,
                0.0,
            ]
        })
        .unwrap();
        assert_eq!(s.texels, 6);
        assert_eq!(s.empty, 0);
        assert_eq!(s.least[..2], [-10000.0, -10000.0]);
        assert_eq!(s.most[..2], [3.0, 3.0]);
        assert_eq!(s.marker, 1);
        // The first row's pairs: (-0.5, 0) beside (3, 3), then (3, 3) beside (3, 3);
        // the second row's pairs have the marker in them.
        assert_eq!((s.pairs, s.agree), (2, 1));
        // (-0.5, 0) is up to 0.5; (1, 1) is past 1 and up to 2; (3, 3) has the
        // magnitude of the root of 18, past 4 and up to 8; the marker is past 16.
        assert_eq!(s.buckets, [0, 1, 0, 2, 0, 2, 0, 1]);
    }
}
