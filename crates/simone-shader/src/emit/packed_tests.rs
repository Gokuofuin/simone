//! The packed form of the 16-bit outputs between the stages
//! (`lower::packed_outputs`): the layout both sides derive from their own
//! element, the round to a half it takes with it, and (offline, over the
//! user's own corpus) every program of the title in both forms.

use super::container::SigElement;
use super::lower::{TEST_PACKED_OUTPUTS, packs, parse_packed_outputs};
use super::validator::Validator;
use super::{HostShader, translate, translate_quad_masked};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

/// Runs `f` with the packed form on or off, whatever the environment says.
pub(super) fn with_packed<T>(on: bool, f: impl FnOnce() -> T) -> T {
    let was = TEST_PACKED_OUTPUTS.replace(Some(on));
    let out = f();
    TEST_PACKED_OUTPUTS.set(was);
    out
}

pub(super) fn element(name: &str, row: u32, col: u8, cols: u8, half: bool) -> SigElement {
    SigElement {
        name: name.into(),
        index: row * 4 + u32::from(col),
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col,
        cols,
        usage: (1 << cols) - 1,
        half,
    }
}

#[test]
fn halves_take_a_dword_for_two_columns_and_nothing_else_changes() {
    for (col, cols, dwords) in [(0, 1, 1), (0, 2, 1), (0, 3, 2), (0, 4, 2), (1, 3, 2), (2, 2, 1), (3, 1, 1)] {
        let mut e = element("TEXCOORD", 3, col, cols, true);
        e.pack_halves();
        assert_eq!((e.comp, e.interp, e.row, e.col, e.cols), (5, 1, Some(3), col, dwords), "{col} {cols}");
        assert_eq!(e.usage, (1 << dwords) - 1, "{col} {cols}");
        assert!(!e.half, "declared once");
        assert!(e.col + e.cols <= 4);
    }
    // What a program uses, by dword.
    for (used, want) in [(0b0000, 0b00), (0b0010, 0b01), (0b0100, 0b10), (0b1001, 0b11)] {
        let mut e = SigElement { usage: used, ..element("TEXCOORD", 0, 0, 4, true) };
        e.pack_halves();
        assert_eq!(e.usage, want, "{used:#b}");
    }
    // 32-bit elements and system values stay.
    let position = SigElement { kind: 3, interp: 4, half: true, ..element("SV_Position", 0, 0, 4, true) };
    for whole in [element("TEXCOORD", 1, 0, 3, false), position] {
        let mut e = whole.clone();
        e.pack_halves();
        assert_eq!(format!("{e:?}"), format!("{whole:?}"));
    }
}

/// The two sides of a pair are packed apart from each other: the producer, which writes every
/// column with one interpolation mode, and the pixel program, which reads some with another.
#[test]
fn both_sides_of_a_pair_get_one_layout() {
    for (col, cols) in [(0, 1), (0, 2), (0, 3), (0, 4), (2, 2), (3, 1)] {
        let mut out = element("TEXCOORD", 2, col, cols, true);
        let mut read = SigElement { interp: 3, usage: 1, ..out.clone() };
        out.pack_halves();
        read.pack_halves();
        assert_eq!(SigElement { usage: 0, ..out.clone() }.key(), SigElement { usage: 0, ..read.clone() }.key());
        assert_eq!(read.usage & !out.usage, 0);
    }
    // Two elements of one register keep apart.
    let (mut a, mut b) = (element("TEXCOORD", 0, 0, 2, true), element("TEXCOORD", 0, 2, 2, true));
    a.pack_halves();
    b.pack_halves();
    assert!(a.col + a.cols <= b.col);
}

impl SigElement {
    /// What links two stages.
    fn key(&self) -> (String, u32, u8, u8, u8, Option<u32>, u8, u8) {
        (self.name.clone(), self.index, self.kind, self.comp, self.interp, self.row, self.col, self.cols)
    }
}

#[test]
fn the_switch_reads_on_off_and_numbers() {
    for (value, want) in [("1", true), (" ON ", true), ("0", false), ("off", false)] {
        assert_eq!(parse_packed_outputs(Some(value)), want, "{value}");
    }
    assert_eq!(parse_packed_outputs(Some("maybe")), parse_packed_outputs(None));
}

/// A host without barycentrics keeps the old form, whatever the switch says.
#[test]
fn a_host_without_barycentrics_keeps_the_old_form() {
    assert!(packs(true, true));
    assert!(!packs(true, false));
    assert!(!packs(false, true));
    assert!(!packs(false, false));
}

/// `x` rounded to a half as `Shader::f16_nearest` emits it.
fn short(x: u32) -> u32 {
    let a = x & 0x7FFF_FFFF;
    let scaled = f32::from_bits(a) * f32::from_bits(0x7780_0000) * f32::from_bits(0x0880_0000);
    let e = ((a << 1) & 0xFF00_0000).max(0x7100_0000) >> 1;
    let sum = (f32::from_bits(e.wrapping_add(0x0780_0000)) + scaled).to_bits();
    let r = (sum >> 13 & 0x7C00) + (sum & 0xFFF);
    let r = if a > 0x7F80_0000 { a >> 13 & 0x3FF | 0x7E00 } else { r };
    r | x >> 16 & 0x8000
}

/// `x` rounded to a half, to nearest even, in integers: the value as a
/// multiple of 2^-149 against the halves' steps.
fn exact(x: u32) -> u32 {
    let (sign, a) = (x >> 16 & 0x8000, x & 0x7FFF_FFFF);
    let r = if a > 0x7F80_0000 {
        a >> 13 & 0x3FF | 0x7E00
    } else if a < 0x0080_0000 {
        0
    } else if a == 0x7F80_0000 {
        0x7C00
    } else {
        // value = mantissa * 2^(e - 150); a half's step here is 2^(max(e, 113) - 137).
        let (e, m) = (a >> 23, u64::from(a & 0x7F_FFFF | 0x80_0000));
        let down = e.max(113) + 13 - e;
        if down > 40 {
            0
        } else {
            let (q, rest, half) = (m >> down, m & ((1 << down) - 1), 1u64 << (down - 1));
            let q = q + u64::from(rest > half || rest == half && q & 1 != 0);
            // (q counts steps; the hidden bit of a normal half adds one to its exponent)
            ((u64::from(e.max(113) - 113) << 10) + q).min(0x7C00) as u32
        }
    };
    r | sign
}

/// Every half, the points between two of them with their neighbours, the ends, f32 denormals,
/// NaNs, and a stride over all bits.
pub(super) fn round_cases() -> impl Iterator<Item = u32> {
    let as_f32 = |h: u32| if h < 0x7C00 { h as u16 } else { 0x7C00 };
    let value = move |h: u32| {
        let h = as_f32(h);
        let (e, m) = (i32::from(h >> 10), f64::from(h & 0x3FF));
        if e == 0 { m * 2f64.powi(-24) } else { (1024.0 + m) * 2f64.powi(e - 25) }
    };
    let around = (0..0x7C00u32).flat_map(move |h| {
        let (lo, tie) = ((value(h) as f32).to_bits(), (((value(h) + value(h + 1)) / 2.0) as f32).to_bits());
        [lo, lo + 1, lo.saturating_sub(1), tie, tie + 1, tie - 1]
    });
    let ends = [0u32, 1, 0x7F_FFFF, 0x80_0000, 0x477F_EFFF, 0x477F_F000, 0x4780_0000, 0x7F7F_FFFF, 0x7F80_0000, 0x7F80_0001, 0x7FC0_0000, 0x7FFF_FFFF];
    around.chain(ends).flat_map(|x| [x, x | 0x8000_0000])
}

#[test]
fn the_short_round_to_a_half_is_exact() {
    for x in round_cases().chain((0..=u32::MAX).step_by(997)) {
        assert_eq!(short(x), exact(x), "{x:#010x}");
    }
    // The model of the reference: known halves.
    for (f, h) in [(1.0f32, 0x3C00), (65504.0, 0x7BFF), (65520.0, 0x7C00), (65519.0, 0x7BFF), (5.960_464_5e-8, 1), (-2.0, 0xC000)] {
        assert_eq!(exact(f.to_bits()), h, "{f}");
    }
}

/// The interface a translation shares with the stage at its other side, a line an element.
fn links(shader: &HostShader, part: FourCC) -> Vec<String> {
    let c = Container::parse(&shader.dxil).expect("a container");
    let Some(part) = c.part(part) else { return Vec::new() };
    let elements = super::signature(part.data).expect("a signature");
    elements
        .iter()
        .filter(|e| e.kind == 0)
        .map(|e| format!("{}{}:{}:{}:{}:{}", e.name, e.index, e.comp, e.row.unwrap_or(99), e.col, e.cols))
        .collect()
}

/// Every program of the corpus (`SIMONE_CHECK_CORPUS`, a `created-shaders.bin`) in both forms and
/// as its quad mask variant, the packed form validated; a line a program into
/// `SIMONE_PACKED_REPORT`: its hash, then for each form the translation's digest (or its error),
/// its size and what the validator says, then its interface packed.
#[test]
#[ignore = "offline: SIMONE_CHECK_CORPUS is a private created-shaders.bin"]
fn every_program_of_the_corpus_packs() {
    let (Some(corpus), Some(report)) = (std::env::var_os("SIMONE_CHECK_CORPUS"), std::env::var_os("SIMONE_PACKED_REPORT"))
    else {
        return;
    };
    super::set_host_max_wave(32);
    let bytes = std::fs::read(corpus).unwrap();
    assert!(bytes.starts_with(b"VICPSHD1"));
    let (mut at, mut programs) = (8, Vec::new());
    while at + 4 <= bytes.len() {
        let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let Some(container) = bytes.get(at + 4..at + 4 + len) else { break };
        programs.push(container);
        at += 4 + len;
    }
    // The programs with an interface first; compute programs, the slowest, have only the round.
    programs.sort_by_key(|c| {
        Container::parse(c).is_ok_and(|c| [FourCC::ISG1, FourCC::OSG1].iter().all(|&p| c.part(p).is_none_or(|p| p.data.len() <= 8)))
    });
    let next = std::sync::atomic::AtomicUsize::new(0);
    let report = std::sync::Mutex::new(std::io::BufWriter::new(std::fs::File::create(report).unwrap()));
    std::thread::scope(|scope| {
        for _ in 0..10 {
            scope.spawn(|| {
                let mut validator = Validator::load(Validator::default_path().as_deref()).expect("dxil.dll");
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&container) = programs.get(i) else { break };
                    let mut line = blake3::hash(container).to_hex()[..16].to_owned();
                    let mut interface = String::new();
                    let make: [fn(&[u8]) -> Result<HostShader, ShaderError>; 2] = [translate, translate_quad_masked];
                    for (quad, make) in make.into_iter().enumerate() {
                        // (the plain form of the variant tells nothing new)
                        for on in [false, true].into_iter().filter(|&on| on || quad == 0) {
                            match with_packed(on, || make(container)) {
                                Err(e) => line.push_str(&format!("\t{}\t0\tnone", e.to_string().replace(['\t', '\n'], " "))),
                                Ok(s) => {
                                    let digest = blake3::hash(&s.dxil).to_hex()[..16].to_owned();
                                    let mut copy = s.dxil.clone();
                                    let valid = if on {
                                        validator.validate(&mut copy).map_or_else(|e| e, |()| "ok".to_owned())
                                    } else {
                                        "-".to_owned()
                                    };
                                    line.push_str(&format!("\t{digest}\t{}\t{}", s.dxil.len(), valid.replace(['\t', '\n', '\r'], " ")));
                                    if on && quad == 0 {
                                        let of = [FourCC::ISG1, FourCC::OSG1, FourCC::PSG1].map(|p| links(&s, p).join(","));
                                        interface = of.join("\t");
                                    } else if on {
                                        let of = links(&s, FourCC::ISG1).join(",");
                                        interface.push_str(&format!("\t{of}"));
                                    }
                                }
                            }
                        }
                    }
                    use std::io::Write;
                    let mut report = report.lock().unwrap();
                    writeln!(report, "{line}\t|\t{interface}").unwrap();
                    report.flush().unwrap();
                }
            });
        }
    });
}

/// Synthetic console programs, drawn on the card and on WARP.
#[cfg(windows)]
mod drawn {
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    use super::super::buffer_tests::gpu::{ONE_AT_A_TIME, buffer, build_valu_cs, device, run_cases, transition};
    use super::super::container::SigElement;
    use super::super::host::Host;
    use super::super::shader::recording;
    use super::super::{HostShader, lower, rect_list_gs, signature, validator};
    use super::{element, exact, links, round_cases, with_packed};
    use crate::dxbc::FourCC;
    use crate::native::{HwStage, NativeProgram, PsInput, StageIo, Usage, VsOutput};
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const LITERAL: u32 = 255;

    fn vgpr(n: u32) -> u32 {
        256 + n
    }

    fn vop1(op: u32, dst: u32, src: u32) -> u32 {
        0x7E00_0000 | dst << 17 | op << 9 | src
    }

    fn vop2(op: u32, dst: u32, src0: u32, src1: u32) -> u32 {
        op << 25 | dst << 17 | src1 << 9 | src0
    }

    /// `dst = v[src] * a + b`.
    fn scaled(dst: u32, src: u32, a: f32, b: f32) -> [u32; 4] {
        [vop2(0x08, dst, LITERAL, src), a.to_bits(), vop2(0x03, dst, LITERAL, dst), b.to_bits()]
    }

    /// `exp`: 0 to 7 a target, 12 the position, 32 and on a parameter.
    fn exp(target: u32, enabled: u32, src: [u32; 4], done: bool) -> [u32; 2] {
        let end = if done { 1 << 12 | 1 << 11 } else { 0 };
        [0x3E << 26 | end | target << 4 | enabled, src[0] | src[1] << 8 | src[2] << 16 | src[3] << 24]
    }

    /// `dst` = the half (`high`) of attribute `attr`'s channel, weighed with i and j in `ij`.
    fn interp_f16(dst: u32, attr: u32, chan: u32, high: bool, ij: u32) -> [u32; 4] {
        let of = attr | chan << 6 | u32::from(high) << 8;
        let vop3 = |op: u32| 0x35 << 26 | op << 16 | dst;
        [vop3(0x342), vgpr(ij) << 9 | of, vop3(0x35A), vgpr(dst) << 18 | vgpr(ij + 1) << 9 | of]
    }

    fn vintrp(op: u32, dst: u32, attr: u32, chan: u32, src: u32) -> u32 {
        0x32 << 26 | dst << 18 | op << 16 | attr << 10 | chan << 8 | src
    }

    /// Row 0 the position, rows 1 and 2 halves of one parameter (four and three), row 3 four
    /// halves read flat, row 4 three halves of a dword each, row 5 two 32-bit floats.
    fn between() -> Vec<SigElement> {
        let position = SigElement { kind: 3, interp: 4, usage: 0, ..element("SV_Position", 0, 0, 4, false) };
        let halves = [(1, 4), (2, 3), (3, 4), (4, 3)].map(|(row, cols)| element("TEXCOORD", row, 0, cols, true));
        let mut all = vec![position];
        all.extend(halves);
        all.push(element("TEXCOORD", 5, 0, 2, false));
        for e in &mut all {
            e.usage = 0;
        }
        all[0].index = 0;
        all
    }

    fn translate(stage: HwStage, words: &[u32], io: StageIo, inputs: Vec<SigElement>, outputs: Vec<SigElement>) -> HostShader {
        let native = NativeProgram {
            stage,
            wave64: false,
            vgprs: 40,
            layout: Vec::new(),
            used: Vec::new(),
            io,
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let parts = lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs,
            outputs,
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let l = lower::lower(&parts).expect("lower");
        let shader = HostShader {
            stage,
            dxil: l.dxil,
            user_data: l.user_data,
            static_samplers: Vec::new(),
            samplers: l.samplers,
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: l.half_views,
            half_accesses: l.half_accesses,
            lds_meetings: l.lds_meetings,
            constant_reads: l.constant_reads,
            slot_views: l.slot_views,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            v.validate(&mut shader.dxil.clone()).expect("DXIL validation failed");
        }
        shader
    }

    /// Every value differs from vertex to vertex, and not by the same step (`v2` is the square
    /// of the vertex's number), so a wrong vertex order shows.
    fn vertex_program() -> HostShader {
        // v0 the number; v1 it as a float, v2 its square, v3 its low bit.
        let mut w = vec![vop1(0x06, 1, vgpr(0)), vop2(0x08, 2, vgpr(1), 1), vop2(0x1B, 3, 129, 0), vop1(0x06, 3, vgpr(3))];
        // The position v[4:7], w from 1 to 2.4.
        w.extend(scaled(7, 1, 0.2, 1.0));
        w.extend(scaled(4, 3, 1.8, -0.9));
        w.extend(scaled(5, 1, 0.25, -0.9));
        w.extend([vop2(0x08, 4, vgpr(4), 7), vop2(0x08, 5, vgpr(5), 7)]);
        w.extend(scaled(6, 7, 0.5, 0.0));
        w.extend(exp(12, 15, [4, 5, 6, 7], true));
        // 14 halves as floats in v[10:23], packed in v[24:30]; the last of row 2 is no element's.
        for k in 0..14u32 {
            w.extend(scaled(10 + k, if k % 3 == 1 { 3 } else { 2 }, 0.37 * (k as f32 - 5.5), 3.0 - k as f32));
        }
        for k in 0..6u32 {
            w.push(vop2(0x2F, 24 + k, vgpr(10 + 2 * k), 11 + 2 * k));
        }
        w.extend(exp(32, 15, [24, 25, 26, 27], false));
        w.extend(exp(33, 3, [28, 29, 0, 0], false));
        // Row 4: one half to a dword.
        for k in 0..3u32 {
            w.push(vop1(0x0A, 31 + k, vgpr(21 + k)));
        }
        w.extend(exp(34, 7, [31, 32, 33, 0], false));
        w.extend(exp(35, 3, [2, 7, 0, 0], false));
        w.push(S_ENDPGM);
        let param = |row: u8, param: u8, fp16: bool, pack2: bool| VsOutput { usage: Usage::Generic, row, param, fp16, pack2 };
        let outputs = vec![param(1, 0, true, true), param(3, 1, true, true), param(4, 2, true, false), param(5, 3, false, false)];
        translate(HwStage::Vs, &w, StageIo::Vs { inputs: Vec::new(), outputs }, Vec::new(), between())
    }

    /// Four targets: row 1; row 2 and the first of row 4 (at the centroid); row 3, flat; row 5
    /// and the rest of row 4.
    fn pixel_program() -> HostShader {
        let mut w = Vec::new();
        let mut half = |dst: u32, attr: u32, h: u32, ij: u32| {
            w.extend(interp_f16(30, attr, h / 2, !h.is_multiple_of(2), ij));
            w.push(vop1(0x0B, dst, vgpr(30)));
        };
        for h in 0..7 {
            half(10 + h, 0, h, 0);
        }
        for ch in 0..3 {
            half(if ch == 0 { 17 } else { 23 + ch }, 2, 2 * ch, 2);
        }
        for ch in 0..2 {
            w.push(vintrp(2, 31, 1, ch, 2));
            w.push(vop1(0x0B, 18 + 2 * ch, vgpr(31)));
            w.push(vop2(0x16, 32, 144, 31));
            w.push(vop1(0x0B, 19 + 2 * ch, vgpr(32)));
        }
        for ch in 0..2 {
            w.extend([vintrp(0, 22 + ch, 3, ch, 0), vintrp(1, 22 + ch, 3, ch, 1)]);
        }
        for target in 0..4u32 {
            w.extend(exp(target, 15, std::array::from_fn(|c| 10 + 4 * target + c as u32), target == 3));
        }
        w.push(S_ENDPGM);
        let input = |row: u8, attr: u8, flat: bool, fp16: bool, pack2: bool| PsInput {
            usage: Usage::Generic,
            row,
            mask: 15,
            attr,
            flat,
            fp16,
            pack2,
            row2: row,
        };
        let inputs = vec![
            input(1, 0, false, true, true),
            input(3, 1, true, true, true),
            input(4, 2, false, true, false),
            input(5, 3, false, false, false),
        ];
        let targets = (0..4)
            .map(|n| SigElement { kind: 16, index: n, interp: 0, usage: 0, ..element("SV_Target", n, 0, 4, false) })
            .collect();
        // The weights at the pixel's centre in v[0:1], at the centroid in v[2:3].
        let io = StageIo::Ps { inputs, input_addr: 0b110, db_shader_control: 0, patches: Vec::new() };
        translate(HwStage::Ps, &w, io, between(), targets)
    }

    const SIDE: u32 = 64;

    /// The four targets after a draw of `count` vertices: per pixel 16 floats, as bits.
    fn draw(host: &Host, vs: &HostShader, ps: &HostShader, strip: bool, count: u32) -> Result<Vec<[u32; 16]>, String> {
        let (root, pso) = host.pipeline(vs, ps)?;
        let device = &host.device;
        let e = |e: windows::core::Error| e.message().to_string();
        // SAFETY: D3D12 calls on live objects with valid descriptions; everything the list uses
        // outlives its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).map_err(e)?;
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(e)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).map_err(e)?;
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 4,
                    ..Default::default()
                })
                .map_err(e)?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let first = heap.GetCPUDescriptorHandleForHeapStart();
            let size = u64::from(SIDE * SIDE * 16);
            let back = buffer(device, 4 * size, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let mut targets = Vec::new();
            for n in 0..4usize {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: SIDE.into(),
                    Height: SIDE,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                };
                let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut r)
                    .map_err(e)?;
                let r = r.ok_or("no target")?;
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first.ptr + n * step };
                device.CreateRenderTargetView(&r, None, at);
                list.ClearRenderTargetView(at, &[-1234.5; 4], None);
                targets.push(r);
            }
            list.SetGraphicsRootSignature(&root);
            // (user data: only the quad mask variant's, every sample's pixel kept)
            for (k, s) in [vs, ps].into_iter().enumerate() {
                let words = vec![u32::MAX; s.user_data_dwords().max(1) as usize];
                list.SetGraphicsRoot32BitConstants(k as u32, words.len() as u32, words.as_ptr().cast(), 0);
            }
            list.IASetPrimitiveTopology(if strip { D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP } else { D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST });
            let side = SIDE as f32;
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: side, Height: side, MaxDepth: 1.0, ..Default::default() }]);
            let whole = windows::Win32::Foundation::RECT { left: 0, top: 0, right: SIDE as i32, bottom: SIDE as i32 };
            list.RSSetScissorRects(&[whole]);
            list.OMSetRenderTargets(4, Some(&first), true, None);
            list.DrawInstanced(count, 1, 0, 0);
            for (n, r) in targets.iter().enumerate() {
                list.ResourceBarrier(&[transition(r, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&back),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: n as u64 * size,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                                Width: SIDE,
                                Height: SIDE,
                                Depth: 1,
                                RowPitch: SIDE * 16,
                            },
                        },
                    },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            }
            list.Close().map_err(e)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(e)?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(e)?;
            queue.Signal(&fence, 1).map_err(e)?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                device.GetDeviceRemovedReason().map_err(e)?;
                if start.elapsed().as_secs() > 60 {
                    return Err("the draw did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(e)?;
            let words = std::slice::from_raw_parts(p.cast::<u32>(), (4 * size / 4) as usize);
            let pixels = (SIDE * SIDE) as usize;
            let out = (0..pixels)
                .map(|i| std::array::from_fn(|c| words[(c / 4) * pixels * 4 + i * 4 + c % 4]))
                .collect();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// The same draws in both forms: list and strip, both windings, with perspective. The
    /// 32-bit row and the flat halves come out bit for bit; an interpolated half within two
    /// steps of a half (the host's interpolators and the program's own weights round apart).
    #[test]
    fn a_pair_draws_the_same_in_both_forms() {
        let make = |on| with_packed(on, || (vertex_program(), pixel_program(), lower::with_quad_mask(pixel_program)));
        let (plain, packed) = (make(false), make(true));
        for (vs, ps, quad) in [&plain, &packed] {
            assert_eq!(links(vs, FourCC::OSG1), links(ps, FourCC::ISG1));
            assert_eq!(links(vs, FourCC::OSG1), links(quad, FourCC::ISG1));
        }
        let interface = ["TEXCOORD4:5:1:0:2", "TEXCOORD8:5:2:0:2", "TEXCOORD12:5:3:0:2", "TEXCOORD16:5:4:0:2", "TEXCOORD20:9:5:0:2"];
        assert_eq!(links(&packed.0, FourCC::OSG1), interface);
        assert!(links(&plain.0, FourCC::OSG1)[0].starts_with("TEXCOORD4:9:1:0:4"));
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            for (strip, count) in [(true, 8), (false, 9)] {
                let run = |vs, ps| draw(&host, vs, ps, strip, count).unwrap_or_else(|e| panic!("{label}: {e}"));
                let (a, b, q) = (run(&plain.0, &plain.1), run(&packed.0, &packed.1), run(&packed.0, &packed.2));
                let clear = (-1234.5f32).to_bits();
                let (mut covered, mut worst) = (0, 0f32);
                for (i, (a, b)) in a.iter().zip(&b).enumerate() {
                    covered += usize::from(a[0] != clear);
                    for c in 0..16 {
                        // rows 3 (channels 8 to 11) and 5 (12, 13)
                        if a[0] == clear || (8..14).contains(&c) {
                            assert_eq!(a[c], b[c], "{label}: pixel {i} channel {c}");
                            continue;
                        }
                        let (x, y) = (f32::from_bits(a[c]), f32::from_bits(b[c]));
                        let step = (x.abs().max(2f32.powi(-14)).log2().floor() - 10.0).exp2();
                        worst = worst.max((x - y).abs() / step);
                        assert!((x - y).abs() <= 2.0 * step + 2e-4, "{label}: pixel {i} channel {c}: {x} and {y}");
                    }
                }
                assert!(covered > 500, "{label}: {covered} pixels");
                assert!(b == q, "{label}: the quad mask variant with every pixel kept");
                eprintln!("{label}, strip {strip}: {covered} pixels, worst {worst} steps of a half");
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }

    /// What the packed form emits: whole dwords stored as they are, no 32-bit float input left
    /// for a half, and the short round.
    #[test]
    fn the_packed_form_stores_dwords_and_reads_vertices() {
        let count = |calls: &[String], name: &str| calls.iter().filter(|c| c.contains(name)).count();
        let (_, vs) = recording(|| with_packed(true, vertex_program));
        // Rows 1 and 2 two dwords each, row 3 two, row 4 two (three halves).
        assert_eq!(count(&vs, "storeOutput.i32"), 8, "{vs:?}");
        assert_eq!(count(&vs, "storeOutput.f32"), 6);
        // (the halves of row 4 come out of a round of their own; no half is widened to be stored)
        assert_eq!(count(&vs, "legacyF16ToF32"), 0);
        let (_, ps) = recording(|| with_packed(true, pixel_program));
        // (a first half whose register is read once more is evaluated too: the clean-up drops it)
        assert_eq!(count(&ps, "attributeAtVertex.i32"), 60, "three vertices of ten halves, twice");
        assert_eq!(count(&ps, "attributeAtVertex.f32"), 0);
        assert_eq!(count(&ps, "loadInput.i32"), 2, "the flat row's dwords, whole");
        let (_, old) = recording(|| with_packed(false, pixel_program));
        assert_eq!(count(&old, "attributeAtVertex"), 0);
        assert_eq!(count(&old, "loadInput.i32"), 0);
    }

    /// The rectangle stage of a packed vertex program: it translates and validates, and links.
    #[test]
    fn a_rectangle_stage_keeps_packed_halves() {
        with_packed(true, || {
            let (vs, ps) = (vertex_program(), pixel_program());
            // The title's container: its signature alone.
            let title = super::super::container::build(&[(b"OSG1", title_signature().as_slice())]);
            let gs = rect_list_gs(&vs.dxil, Some(&ps.dxil), &title).expect("a rectangle stage");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                v.validate(&mut gs.clone()).expect("DXIL validation failed");
            }
            let shader = HostShader { dxil: gs, ..vertex_program() };
            assert_eq!(links(&shader, FourCC::OSG1), links(&ps, FourCC::ISG1));
            let (_, calls) = recording(|| rect_list_gs(&vs.dxil, None, &title).expect("a rectangle stage"));
            assert!(calls.iter().any(|c| c.contains("legacyF16ToF32")), "the halves are continued as floats");
        });
    }

    /// [`between`] as the console's container lists it: halves of raw type 6.
    fn title_signature() -> Vec<u8> {
        let elements = between();
        let mut part = super::super::container::signature(&elements, false);
        for (i, e) in elements.iter().enumerate() {
            if e.half {
                part[8 + 32 * i + 16] = 6;
            }
        }
        assert_eq!(signature(&part).expect("a signature").iter().filter(|e| e.half).count(), 4);
        part
    }

    /// `v_cvt_f16_f32` with the packed form's short round, on the card and on WARP.
    #[test]
    fn the_short_round_runs_as_the_model_says() {
        let shader = with_packed(true, || build_valu_cs(&[vop1(0x0A, 0, vgpr(1))]));
        let cases: Vec<[u32; 4]> = round_cases().step_by(7).chain((0..=u32::MAX).step_by(65_521)).map(|x| [x, 0, 0, 0]).collect();
        run_cases(&shader, &cases, |backend, [x, ..], got| {
            assert_eq!(got & 0xFFFF, exact(x), "{backend}: {x:#010x}");
        });
    }
}
