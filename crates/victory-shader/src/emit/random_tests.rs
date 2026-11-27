//! Random programs through every stage of the translator: each one must
//! translate or be refused with a reason, never panic. A panic in the
//! translator is a refusal at run time ([`super::contained`]), but it is
//! still a bug: the program could have translated, or been refused with
//! something a person can act on.
//!
//! Programs are made from random instructions the decoder accepts and from
//! the tests' own programs with random changes, then run as compute
//! programs (console waves of 32 and 64 lanes, hosts of 32 and 64) and as
//! pixel programs. The run is the same for the same seed.
//!
//! By default a short run with a fixed seed (part of `cargo test`). A
//! longer one: `VICTORY_RANDOM_PROGRAMS=<count>` and `VICTORY_RANDOM_SEED=<n>`
//! (the seed a failure names), for example
//! `VICTORY_RANDOM_PROGRAMS=200000 cargo test -p victory-shader --lib random_programs -- --nocapture`.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::container::{self, SigElement};
use super::{Container, FourCC, HostShader, emit, lower};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, PsInput, ResourceType, RootParam, RootType, StageIo, Usage,
    UsedResource,
};
use crate::{ShaderError, gfx10, io, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

/// A small, fast generator (xorshift64*), so a seed names a run.
struct Rng(u64);

impl Rng {
    /// Every seed its own run (splitmix64 of the seed; never zero).
    fn new(seed: u64) -> Rng {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Rng((z ^ (z >> 31)) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn word(&mut self) -> u32 {
        (self.next() >> 32) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        ((self.next() >> 33) % u64::from(n.max(1))) as u32
    }
    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }
}

/// First-dword bits of each encoding (value, bits fixed by it), as in the
/// table at the top of `gfx10`, and how many dwords it takes.
const ENCODINGS: [(u32, u32, usize); 17] = [
    (0x0000_0000, 0x8000_0000, 1), // VOP2
    (0x7E00_0000, 0xFE00_0000, 1), // VOP1
    (0x7C00_0000, 0xFE00_0000, 1), // VOPC
    (0x8000_0000, 0xC000_0000, 1), // SOP2
    (0xB000_0000, 0xF000_0000, 1), // SOPK
    (0xBE80_0000, 0xFF80_0000, 1), // SOP1
    (0xBF00_0000, 0xFF80_0000, 1), // SOPC
    (0xC800_0000, 0xFC00_0000, 1), // VINTRP
    (0xCC00_0000, 0xFC00_0000, 2), // VOP3P
    (0xD400_0000, 0xFC00_0000, 2), // VOP3
    (0xD800_0000, 0xFC00_0000, 2), // DS
    (0xDC00_0000, 0xFC00_0000, 2), // FLAT / GLOBAL / SCRATCH
    (0xE000_0000, 0xFC00_0000, 2), // MUBUF
    (0xE800_0000, 0xFC00_0000, 2), // MTBUF
    (0xF000_0000, 0xFC00_0000, 2), // MIMG
    (0xF400_0000, 0xFC00_0000, 2), // SMEM
    (0xF800_0000, 0xFC00_0000, 2), // EXP
];

/// Whether `words` (with an `s_endpgm` after them) decode, every opcode one
/// the translator knows by name.
fn decodes(words: &[u32]) -> bool {
    let code: Vec<u8> = words
        .iter()
        .chain([S_ENDPGM].iter())
        .flat_map(|w| w.to_le_bytes())
        .collect();
    gfx10::decode(&code).is_ok_and(|list| list.iter().all(|i| i.name().is_some()))
}

/// What a random program starts with: the table's two descriptors loaded
/// as the title's programs load them, `s[8:11]` (the SRV) and `s[12:15]`
/// (the UAV), so that memory instructions find a descriptor.
const PROLOGUE: [u32; 5] = [
    0xBE85_0380, // s_mov_b32 s5, 0
    0xF408_0202,
    0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
    0xF408_0302,
    0xFA00_0020, // s_load_dwordx4 s[12:15], s[4:5], 0x20
];

/// One random instruction, its operands mostly in the low registers so
/// that instructions read what others wrote.
fn instruction(rng: &mut Rng) -> Vec<u32> {
    let (value, fixed, len) = ENCODINGS[rng.below(ENCODINGS.len() as u32) as usize];
    let mut first = value | (rng.word() & !fixed);
    if rng.chance(70) {
        // Low 9-bit source fields: low SGPRs, low VGPRs (256+) or inline constants.
        let src = match rng.below(3) {
            0 => rng.below(16),
            1 => 256 + rng.below(16),
            _ => 128 + rng.below(80),
        };
        first = (first & !0x1FF) | (src & 0x1FF);
    }
    let mut words = vec![first];
    for _ in 1..len {
        let mut w = rng.word();
        if rng.chance(70) {
            // Register fields in the second dword, kept low.
            w &= 0x0F0F_0F0F | 0x8000_0000;
        }
        if matches!(value, 0xE000_0000 | 0xE800_0000 | 0xF000_0000) && rng.chance(80) {
            // The resource (and sampler) descriptor: one the prologue loads.
            w = (w & !(0x3FF << 16)) | (2 + rng.below(2)) << 16 | 2 << 21;
        }
        words.push(w);
    }
    if rng.chance(15) {
        words.push(rng.word()); // a literal or an extra address dword
    }
    words
}

/// A random program the decoder accepts, without its `s_endpgm`: random
/// instructions, and sometimes branches between them (forward, and now and
/// then back: a loop).
fn random_program(rng: &mut Rng) -> Vec<u32> {
    let mut insts: Vec<Vec<u32>> = vec![
        PROLOGUE[..1].to_vec(),
        PROLOGUE[1..3].to_vec(),
        PROLOGUE[3..].to_vec(),
    ];
    let want = 1 + rng.below(24);
    let mut tries = 0;
    while insts.len() < 3 + want as usize && tries < want * 40 {
        tries += 1;
        let i = instruction(rng);
        let mut with = insts.concat();
        with.extend_from_slice(&i);
        if decodes(&with) {
            insts.push(i);
        }
    }
    for _ in 0..rng.below(4) {
        if insts.len() < 2 {
            break;
        }
        // s_branch, s_cbranch_scc0/scc1/vccz/vccnz/execz/execnz
        const BRANCHES: [u32; 7] = [2, 4, 5, 6, 7, 8, 9];
        let op = BRANCHES[rng.below(BRANCHES.len() as u32) as usize];
        let from = rng.below(insts.len() as u32) as usize;
        // The target, as an instruction index after the branch is put in:
        // forward (up to the end), or back (a loop, not with s_branch).
        let back = op != 2 && rng.chance(20);
        let to = if back {
            rng.below(from as u32 + 1) as usize
        } else {
            from + 1 + rng.below((insts.len() - from) as u32) as usize
        };
        let at = |list: &[Vec<u32>], i: usize| list[..i].iter().map(Vec::len).sum::<usize>() as i64;
        let mut with = insts.clone();
        with.insert(from, Vec::new());
        let offset = at(&with, to + usize::from(!back)) - (at(&with, from) + 1);
        let Ok(simm) = i16::try_from(offset) else {
            continue;
        };
        with[from] = vec![0xBF80_0000 | op << 16 | u32::from(simm as u16)];
        if decodes(&with.concat()) {
            insts = with;
        }
    }
    insts.concat()
}

/// Programs of the tests: their instructions, without the `s_endpgm`.
const SEEDS: &[&[u32]] = &[
    // v_interp_mov_f32 v3, p0, attr0.z
    &[0xC80E_0202],
    // s_mov_b32 s5, 0; s_load_dwordx4 s[8:11], s[4:5], 0; v_lshlrev_b32 v1, 2, v0;
    // buffer_store_dword v0, v1, s[8:11], 0 offen
    &[
        0xBE85_0380,
        0xF408_0202,
        0xFA00_0000,
        0x3402_0082,
        0xE070_1000,
        0x8002_0001,
    ],
    // the same with a wave-wide sum in between (v_add_f32 dpp row_shr:1)
    &[
        0xBE85_0380,
        0xF408_0202,
        0xFA00_0000,
        0x3402_0082,
        0x0604_00FA,
        0xFF01_1100,
        0xE070_1000,
        0x8002_0101,
    ],
    // v_cmp_gt_u32 vcc, 16, v0; s_and_saveexec_b32 s6, vcc_lo; v_mov_b32 v1, 1; s_or_b32 exec_lo, exec_lo, s6
    &[0x7D88_0090, 0xBE86_3C6A, 0x7E02_0281, 0x887E_067E],
    // s_load_dwordx4 then a ds_write_b32 / ds_read_b32 pair round a barrier
    &[
        0xBE85_0380,
        0xF408_0202,
        0xFA00_0000,
        0x3402_0082,
        0xD834_0000,
        0x0000_0001,
        0xBF8A_0000,
        0xD8D8_0000,
        0x0200_0001,
    ],
];

/// `words` with a few random changes: bits flipped, instructions added,
/// removed or repeated.
fn mutated(rng: &mut Rng, words: &[u32]) -> Vec<u32> {
    let mut w = words.to_vec();
    for _ in 0..1 + rng.below(3) {
        match rng.below(4) {
            0 if !w.is_empty() => {
                let at = rng.below(w.len() as u32) as usize;
                // Operand bits more often than the encoding's.
                let bit = if rng.chance(80) {
                    rng.below(26)
                } else {
                    rng.below(32)
                };
                w[at] ^= 1 << bit;
            }
            1 => {
                let at = rng.below(w.len() as u32 + 1) as usize;
                let i = instruction(rng);
                w.splice(at..at, i);
            }
            2 if w.len() > 1 => {
                let at = rng.below(w.len() as u32) as usize;
                w.remove(at);
            }
            _ if !w.is_empty() => {
                let at = rng.below(w.len() as u32) as usize;
                w.insert(at, w[at]);
            }
            _ => {}
        }
    }
    if decodes(&w) { w } else { words.to_vec() }
}

fn compute(words: &[u32], wave64: bool, threads: u32) -> NativeProgram {
    let table = |kind, at| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 32,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![table(ResourceType::Srv, 0), table(ResourceType::Uav, 8)],
        // 5 user SGPRs, the group id x, 16 KiB of LDS.
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1 | 1 << 7 | 32 << 15,
            threads: [threads, 1, 1],
        }),
        code: words
            .iter()
            .chain([S_ENDPGM].iter())
            .flat_map(|w| w.to_le_bytes())
            .collect(),
    }
}

fn pixel(words: &[u32]) -> NativeProgram {
    NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 32,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![PsInput {
                usage: Usage::Generic,
                row: 0,
                mask: 0b1111,
                attr: 0,
                flat: false,
                fp16: false,
                pack2: false,
                row2: 0,
            }],
            input_addr: 1 << 1 | 1 << 5,
            db_shader_control: 0,
            patches: vec![],
        },
        code: words
            .iter()
            .chain([S_ENDPGM].iter())
            .flat_map(|w| w.to_le_bytes())
            .collect(),
    }
}

/// The container a pixel program is translated with: one float4 input,
/// one target.
fn pixel_container() -> Vec<u8> {
    let element = |name: &str, kind, usage| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage,
        half: false,
    };
    let isg1 = container::signature(&[element("TEXCOORD", 0, 0)], true);
    let osg1 = container::signature(&[element("SV_Target", 16, 15)], false);
    crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)])
}

/// Every stage, as `translate` runs them.
fn stages(c: &Container, native: &NativeProgram) -> Result<HostShader, ShaderError> {
    let p = crate::spill::build(native)?;
    let st = structure::structure(&p);
    let res = resource::track(&p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(&p, native)?;
    let st = st?;
    emit(c, native, &p, &st, &io, &res)
}

thread_local! {
    /// Set while this module runs a program: its panics are noted here,
    /// where they happened, instead of printed.
    static NOTED: RefCell<Option<String>> = const { RefCell::new(None) };
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Notes the place of this module's panics; other threads' panics are
/// printed as before.
fn install_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if QUIET.get() {
                let at = info
                    .location()
                    .map_or_else(String::new, |l| format!("{}:{}", l.file(), l.line()));
                NOTED.set(Some(at));
            } else {
                before(info);
            }
        }));
    });
}

/// The place and message of the panic `run` made, if it made one.
fn panic_of(run: impl FnOnce() -> Result<HostShader, ShaderError>) -> Option<(String, String)> {
    QUIET.set(true);
    let got = super::contained(run);
    QUIET.set(false);
    match got {
        Err(ShaderError::Panicked(message)) => Some((NOTED.take().unwrap_or_default(), message)),
        _ => None,
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

#[test]
fn random_programs_translate_or_are_refused() {
    install_hook();
    let count = setting("VICTORY_RANDOM_PROGRAMS", 300);
    let seed = setting("VICTORY_RANDOM_SEED", 0x5EED_C0DE);
    let mut rng = Rng::new(seed);
    let (pixel_bytes, plain_bytes) = (pixel_container(), crate::dxbc::build(&[]));
    let container = Container::parse(&pixel_bytes).expect("the pixel container parses");
    let plain = Container::parse(&plain_bytes).expect("an empty container parses");
    // Where it panicked: (how often, the first program, its run and the message).
    let mut found: BTreeMap<String, (u32, Vec<u32>, String, String)> = BTreeMap::new();
    let (mut translated, mut branching) = (0u32, 0u32);
    let mut refused: BTreeMap<String, u32> = BTreeMap::new();
    for _ in 0..count {
        let words = if rng.chance(50) {
            random_program(&mut rng)
        } else {
            let seed = SEEDS[rng.below(SEEDS.len() as u32) as usize];
            mutated(&mut rng, seed)
        };
        branching += u32::from(
            words
                .iter()
                .any(|&w| w >> 23 == 0x17F && (2..=9).contains(&(w >> 16 & 0x7F))),
        );
        let runs: [(&str, NativeProgram, &Container, u32); 5] = [
            ("cs wave32, host 32", compute(&words, false, 64), &plain, 32),
            ("cs wave64, host 64", compute(&words, true, 64), &plain, 64),
            ("cs wave64, host 32", compute(&words, true, 64), &plain, 32),
            (
                "cs wave64 128 threads, host 32",
                compute(&words, true, 128),
                &plain,
                32,
            ),
            ("ps", pixel(&words), &container, 64),
        ];
        for (what, native, c, host) in runs {
            lower::set_thread_max_wave(Some(host));
            let mut ok = false;
            let mut why = String::new();
            let panicked = panic_of(|| {
                let r = stages(c, &native);
                ok = r.is_ok();
                if let Err(e) = &r {
                    why = e.to_string();
                }
                r
            });
            translated += u32::from(ok);
            if !ok && panicked.is_none() {
                let reason: String = why
                    .split(": ")
                    .last()
                    .unwrap_or("")
                    .chars()
                    .take(70)
                    .collect();
                *refused.entry(reason).or_insert(0u32) += 1;
            }
            if let Some((at, message)) = panicked {
                let entry = found
                    .entry(at)
                    .or_insert_with(|| (0, words.clone(), what.into(), message));
                entry.0 += 1;
            }
        }
        lower::set_thread_max_wave(None);
    }
    for (at, (n, words, what, message)) in &found {
        let listing: Vec<String> = words.iter().map(|w| format!("{w:#010x}")).collect();
        eprintln!(
            "panicked {n} times at {at}: {message}\n  first as {what}: [{}]",
            listing.join(", ")
        );
    }
    let mut reasons: Vec<_> = refused.into_iter().collect();
    reasons.sort_by_key(|r| std::cmp::Reverse(r.1));
    for (reason, n) in reasons.iter().take(12) {
        eprintln!("refused {n:6}: {reason}");
    }
    eprintln!(
        "{count} programs (seed {seed:#x}, {branching} with branches), {translated} runs translated, {} places panicked",
        found.len()
    );
    assert!(
        found.is_empty(),
        "the translator panicked; the programs are listed above"
    );
}

#[test]
fn the_seed_programs_decode() {
    for (i, seed) in SEEDS.iter().enumerate() {
        assert!(decodes(seed), "seed {i}");
    }
    let mut rng = Rng::new(1);
    for _ in 0..50 {
        assert!(decodes(&random_program(&mut rng)));
    }
}
