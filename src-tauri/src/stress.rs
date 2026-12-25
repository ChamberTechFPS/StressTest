//! CPU and RAM load whose results are checked, so instability shows up as a wrong answer
//! instead of only as a crash.
//!
//! Three workloads, one worker thread pinned to each logical CPU:
//! - HEAT: AVX2/AVX-512 FMA matrix multiply that fits in L2. Maximum power and heat.
//! - INT:  integer hash chain with random access. Light enough that a single core boosts to its
//!         top clock, which is where Curve Optimizer / per-core undervolts fail.
//! - MEM:  write a pattern over most of free RAM, read it back, then the same with the inverse.
//!
//! HEAT and INT are compared against golden digests computed on a known-good machine (the math
//! is bit-exact on every CPU), never against a reference made on the PC under test.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const IDLE: u8 = 0;
pub const HEAT: u8 = 1;
pub const INT: u8 = 2;
pub const MEM: u8 = 3;

const N: usize = 64; // 3 matrices x 32 KB: stays in L2
const HEAT_ROUNDS: usize = 48;
const INT_WORDS: usize = 1 << 15; // 256 KB
const INT_STEPS: usize = 400_000;
const SEEDS: usize = 8;

#[rustfmt::skip]
const HEAT_GOLD: [u64; SEEDS] = [0x605b23c79a7193a0, 0xa938b7ee9c18d448, 0x9ed9852b72576453, 0x10b26933e8e45974, 0x5ef43feb6b32a389, 0x2054dc03877d67dc, 0x4a91a1adf252651b, 0x18c7f9227bcb1d47];
#[rustfmt::skip]
const INT_GOLD: [u64; SEEDS] = [0xa1630cc1d14e9537, 0x9f0ae7986997c8be, 0xcc40ca368b1539cf, 0x0f16ed2bddd7e1fd, 0x99d2b5eeeec18113, 0x810fc3664cb60442, 0x7ebe6ca59af9116e, 0x5d6ab09826041f9b];

pub fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn fold(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0000_0100_0000_01B3).rotate_left(23)
}

pub struct Scratch {
    a: Vec<f64>,
    b: Vec<f64>,
    c: Vec<f64>,
    ints: Vec<u64>,
}

impl Scratch {
    pub fn new() -> Self {
        Scratch { a: vec![0.0; N * N], b: vec![0.0; N * N], c: vec![0.0; N * N], ints: vec![0; INT_WORDS] }
    }
}

/// c += a * b. Each element sees the same fused multiply-adds in the same order at any vector
/// width, so the result is bit-identical on every CPU.
#[inline(always)]
fn mm_body(a: &[f64], b: &[f64], c: &mut [f64]) {
    for i in 0..N {
        let crow = &mut c[i * N..(i + 1) * N];
        for k in 0..N {
            let aik = a[i * N + k];
            let brow = &b[k * N..(k + 1) * N];
            for j in 0..N {
                crow[j] = aik.mul_add(brow[j], crow[j]);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn mm_avx2(a: &[f64], b: &[f64], c: &mut [f64]) {
    mm_body(a, b, c)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn mm_avx512(a: &[f64], b: &[f64], c: &mut [f64]) {
    mm_body(a, b, c)
}

fn matmul(a: &[f64], b: &[f64], c: &mut [f64]) {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx512f") {
            return unsafe { mm_avx512(a, b, c) };
        }
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
            return unsafe { mm_avx2(a, b, c) };
        }
    }
    mm_body(a, b, c)
}

/// Widest instruction set the HEAT workload uses on this CPU, for the report.
pub fn simd_level() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx512f") {
            return "AVX-512";
        }
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
            return "AVX2";
        }
    }
    "baseline"
}

pub fn heat_unit(s: &mut Scratch, seed: u64) -> u64 {
    let mut st = seed ^ 0xC4A3_BE12_0F5D_7711;
    for v in s.a.iter_mut().chain(s.b.iter_mut()) {
        // 53 random bits scaled by 2^-53: exact, lands in [0.5, 1.5)
        *v = 0.5 + (splitmix(&mut st) >> 11) as f64 * (1.0 / (1u64 << 53) as f64);
    }
    for _ in 0..HEAT_ROUNDS {
        s.c.fill(0.0);
        matmul(&s.a, &s.b, &mut s.c);
        for (a, c) in s.a.iter_mut().zip(&s.c) {
            *a = c * (1.0 / N as f64); // power of two: exact, keeps values near 1
        }
    }
    s.a.iter().fold(seed, |h, v| fold(h, v.to_bits()))
}

pub fn int_unit(s: &mut Scratch, seed: u64) -> u64 {
    let mut st = seed ^ 0x51ED_2701_93AC_44D9;
    for v in s.ints.iter_mut() {
        *v = splitmix(&mut st);
    }
    let mask = INT_WORDS - 1;
    let (mut x, mut i) = (seed | 1, 0usize);
    for _ in 0..INT_STEPS {
        let v = s.ints[i];
        x = (x ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29).wrapping_add(v >> 7);
        s.ints[i] = x;
        i = (x >> 20) as usize & mask;
    }
    s.ints.iter().fold(x, |h, v| fold(h, *v))
}

#[derive(Debug, PartialEq)]
pub struct MemError {
    pub word: usize,
    pub expected: u64,
    pub got: u64,
}

fn xorshift(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

const MEM_CHUNK: usize = 1 << 20;

fn mem_fill(buf: &mut [u64], seed: u64, flip: u64, go: &dyn Fn() -> bool) {
    let mut x = seed | 1;
    for chunk in buf.chunks_mut(MEM_CHUNK) {
        if !go() {
            return;
        }
        for w in chunk {
            *w = xorshift(&mut x) ^ flip;
        }
    }
}

fn mem_verify(buf: &[u64], seed: u64, flip: u64, go: &dyn Fn() -> bool, verified: &AtomicU64) -> Option<MemError> {
    let mut x = seed | 1;
    for (c, chunk) in buf.chunks(MEM_CHUNK).enumerate() {
        if !go() {
            return None;
        }
        for (i, w) in chunk.iter().enumerate() {
            let expected = xorshift(&mut x) ^ flip;
            if *w != expected {
                return Some(MemError { word: c * MEM_CHUNK + i, expected, got: *w });
            }
        }
        if flip == 0 {
            verified.fetch_add(chunk.len() as u64 * 8, Relaxed);
        }
    }
    None
}

/// One pass: random pattern, verify, inverse pattern, verify. Stops early when `go` turns false.
/// `verified` counts bytes that read back correctly (once per pass, not once per pattern).
pub fn mem_pass(buf: &mut [u64], seed: u64, go: &dyn Fn() -> bool, verified: &AtomicU64) -> Option<MemError> {
    for flip in [0, u64::MAX] {
        mem_fill(buf, seed, flip, go);
        if let Some(e) = mem_verify(buf, seed, flip, go, verified) {
            return Some(e);
        }
    }
    None
}

/// Smallest buffer worth testing per worker, in words (512 KB).
const MEM_MIN: usize = 1 << 16;

/// `words` zeroed words, or None if Windows can't commit them. The OS hands out zeroed pages, so
/// nothing is written here: the first `mem_fill` touches every page, and it can be interrupted.
/// (`vec![0; n]` does the same but aborts the app on failure.)
fn zeroed(words: usize) -> Option<Vec<u64>> {
    let layout = std::alloc::Layout::array::<u64>(words).ok().filter(|l| l.size() > 0)?;
    // SAFETY: the layout is not zero-sized. A non-null result holds `words` u64s, all zero (a valid
    // u64), from the global allocator with exactly the layout Vec uses for this capacity.
    unsafe {
        let p = std::alloc::alloc_zeroed(layout).cast::<u64>();
        (!p.is_null()).then(|| Vec::from_raw_parts(p, words, words))
    }
}

/// Halves `words` until `alloc` succeeds; another program may have taken RAM since we measured.
/// None if not even `MEM_MIN` words fit.
fn fit(mut words: usize, alloc: impl Fn(usize) -> Option<Vec<u64>>) -> Option<Vec<u64>> {
    loop {
        words = words.max(MEM_MIN);
        match alloc(words) {
            None if words > MEM_MIN => words /= 2,
            got => return got,
        }
    }
}

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct Fault {
    pub secs: u64,
    pub source: String,
    pub detail: String,
}

pub struct Worker {
    pub mode: AtomicU8,
    pub units: AtomicU64,
}

pub struct Stress {
    pub workers: Vec<Worker>,
    pub faults: Mutex<Vec<Fault>>,
    /// Bytes of RAM written and read back correctly so far.
    pub mem_verified: AtomicU64,
    /// Words each worker allocates in MEM mode.
    pub mem_words: AtomicU64,
    /// Windows refused a worker even the smallest memory buffer at least once.
    pub mem_refused: AtomicBool,
    /// Test hook: the next finished unit reports a wrong digest.
    pub inject: AtomicBool,
    stop: AtomicBool,
    started: Instant,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Stress {
    /// Spawns one idle worker per logical CPU.
    pub fn start() -> Arc<Stress> {
        let cores = core_affinity::get_core_ids().unwrap_or_default();
        let n = cores.len().max(std::thread::available_parallelism().map_or(1, |n| n.get()));
        let s = Arc::new(Stress {
            workers: (0..n).map(|_| Worker { mode: AtomicU8::new(IDLE), units: AtomicU64::new(0) }).collect(),
            faults: Mutex::new(Vec::new()),
            mem_verified: AtomicU64::new(0),
            mem_words: AtomicU64::new(1 << 20),
            mem_refused: AtomicBool::new(false),
            inject: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            started: Instant::now(),
            threads: Mutex::new(Vec::new()),
        });
        let mut threads = s.threads.lock().unwrap();
        for id in 0..n {
            let (s2, core) = (s.clone(), cores.get(id).copied());
            threads.push(std::thread::spawn(move || {
                // ponytail: one processor group only (64 logical CPUs); Threadrippers need group affinity
                if let Some(core) = core {
                    core_affinity::set_for_current(core);
                }
                s2.work(id);
            }));
        }
        drop(threads);
        s
    }

    pub fn set_all(&self, mode: u8) {
        self.workers.iter().for_each(|w| w.mode.store(mode, Relaxed));
    }

    /// Loads exactly one logical CPU, idles the rest.
    pub fn set_only(&self, cpu: usize, mode: u8) {
        for (i, w) in self.workers.iter().enumerate() {
            w.mode.store(if i == cpu { mode } else { IDLE }, Relaxed);
        }
    }

    pub fn fault(&self, source: &str, detail: String) {
        let secs = self.started.elapsed().as_secs();
        self.faults.lock().unwrap().push(Fault { secs, source: source.into(), detail });
    }

    pub fn fault_count(&self) -> usize {
        self.faults.lock().unwrap().len()
    }

    pub fn units(&self) -> u64 {
        self.workers.iter().map(|w| w.units.load(Relaxed)).sum()
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        for t in self.threads.lock().unwrap().drain(..) {
            let _ = t.join();
        }
    }

    /// A worker's memory buffer. Remembers a refusal, so a run that tested no RAM can't pass.
    fn mem_buffer(&self, alloc: impl Fn(usize) -> Option<Vec<u64>>) -> Option<Vec<u64>> {
        let buf = fit(self.mem_words.load(Relaxed) as usize, alloc);
        if buf.is_none() {
            self.mem_refused.store(true, Relaxed);
        }
        buf
    }

    fn work(&self, id: usize) {
        let me = &self.workers[id];
        let mut scratch = Scratch::new();
        let mut mem: Vec<u64> = Vec::new();
        let mut round = 0u64;
        while !self.stop.load(Relaxed) {
            let mode = me.mode.load(Relaxed);
            if mode != MEM && !mem.is_empty() {
                mem = Vec::new();
            }
            let seed = round % SEEDS as u64;
            match mode {
                HEAT | INT => {
                    let (name, mut got, want) = if mode == HEAT {
                        ("CPU math (AVX)", heat_unit(&mut scratch, seed), HEAT_GOLD[seed as usize])
                    } else {
                        ("CPU integer", int_unit(&mut scratch, seed), INT_GOLD[seed as usize])
                    };
                    if self.inject.swap(false, Relaxed) {
                        got ^= 1;
                    }
                    if got != want {
                        self.fault(name, format!("Logical CPU {id} returned a wrong result (got {got:016x}, expected {want:016x})"));
                    }
                }
                MEM => {
                    if mem.is_empty() {
                        let Some(buf) = self.mem_buffer(zeroed) else {
                            // Nothing fits right now: try again shortly. No unit or byte is counted.
                            std::thread::sleep(Duration::from_millis(25));
                            continue;
                        };
                        mem = buf;
                    }
                    let go = || !self.stop.load(Relaxed) && me.mode.load(Relaxed) == MEM;
                    if let Some(e) = mem_pass(&mut mem, round.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ id as u64, &go, &self.mem_verified) {
                        self.fault(
                            "RAM",
                            format!(
                                "Memory read back wrong on logical CPU {id}: word {} differs in bits {:016x}",
                                e.word,
                                e.expected ^ e.got
                            ),
                        );
                    }
                }
                _ => {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
            }
            me.units.fetch_add(1, Relaxed);
            round += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_match_golden() {
        let mut s = Scratch::new();
        let heat: Vec<u64> = (0..SEEDS as u64).map(|i| heat_unit(&mut s, i)).collect();
        let int: Vec<u64> = (0..SEEDS as u64).map(|i| int_unit(&mut s, i)).collect();
        println!("HEAT {heat:#018x?}\nINT {int:#018x?}");
        assert_eq!(heat, HEAT_GOLD);
        assert_eq!(int, INT_GOLD);
    }

    #[test]
    fn vector_and_scalar_paths_agree() {
        let mut st = 7;
        let a: Vec<f64> = (0..N * N).map(|_| (splitmix(&mut st) >> 11) as f64 / 1e15).collect();
        let (mut c1, mut c2) = (vec![0.0; N * N], vec![0.0; N * N]);
        mm_body(&a, &a, &mut c1);
        matmul(&a, &a, &mut c2);
        assert!(c1.iter().zip(&c2).all(|(x, y)| x.to_bits() == y.to_bits()));
    }

    #[test]
    fn memory_pass_catches_one_flipped_bit() {
        let mut buf = vec![0u64; 100_000];
        let n = AtomicU64::new(0);
        assert_eq!(mem_pass(&mut buf, 9, &|| true, &n), None);
        assert_eq!(n.load(Relaxed), 800_000);
        mem_fill(&mut buf, 9, 0, &|| true);
        buf[77_777] ^= 1 << 40;
        let e = mem_verify(&buf, 9, 0, &|| true, &n).unwrap();
        assert_eq!((e.word, e.expected ^ e.got), (77_777, 1 << 40));
    }

    #[test]
    fn memory_buffer_shrinks_until_it_fits() {
        let buf = zeroed(100_000).unwrap();
        assert_eq!((buf.len(), buf.capacity()), (100_000, 100_000));
        assert!(buf.iter().all(|w| *w == 0));
        // Refused, not aborted: no size, 256 TB (more than a process can address), overflow.
        // black_box: an unused allocation may be optimised away and then "succeeds".
        assert!([0, 1 << 45, usize::MAX].iter().all(|n| std::hint::black_box(zeroed(*n)).is_none()));

        let up_to = |max: usize| move |n: usize| if n <= max { zeroed(n) } else { None };
        let len = |words, max| fit(words, up_to(max)).map(|b| b.len());
        assert_eq!(len(1 << 20, 1 << 20), Some(1 << 20));
        assert_eq!(len(1 << 20, 300_000), Some(1 << 18));
        assert_eq!(len(100_000, 70_000), Some(MEM_MIN));
        assert_eq!(len(0, 1 << 20), Some(MEM_MIN));
        assert_eq!(len(1 << 20, MEM_MIN - 1), None);
    }

    #[test]
    fn only_a_refused_minimum_buffer_is_remembered() {
        let s = Stress::start(); // idle workers, no load
        assert!(s.mem_buffer(|n| if n == MEM_MIN { zeroed(n) } else { None }).is_some());
        assert!(!s.mem_refused.load(Relaxed), "a smaller buffer is still a test");
        assert!(s.mem_buffer(|_| None).is_none());
        assert!(s.mem_refused.load(Relaxed));
        s.stop();
    }

    #[test]
    fn workers_run_clean_and_report_injected_fault() {
        let s = Stress::start();
        s.mem_words.store(1 << 17, Relaxed);
        for mode in [HEAT, INT, MEM] {
            s.set_all(mode);
            std::thread::sleep(Duration::from_millis(400));
        }
        assert!(s.units() > 0 && s.mem_verified.load(Relaxed) > 0);
        assert_eq!(s.fault_count(), 0, "{:?}", s.faults.lock().unwrap());
        s.inject.store(true, Relaxed);
        s.set_only(0, INT);
        std::thread::sleep(Duration::from_millis(300));
        s.stop();
        assert_eq!(s.fault_count(), 1);
    }
}
