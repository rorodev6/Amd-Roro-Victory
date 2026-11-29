//! The offline batch: every shader found goes through the translator, and
//! what it cannot handle yet is tallied (decision 0003).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use victory_shader::emit::host::{self, Host};
use victory_shader::emit::{self, validator::Validator};
use victory_shader::structure::{self, Atom, LaneExit};
use victory_shader::{
    Container, FourCC, HwStage, NativeProgram, RootType, ShaderError, ir, native_programs,
};
use victory_shader::{io, resource};

use crate::shader::{MAX_FILE, Source, sources};

#[derive(Default)]
struct Tally {
    containers: usize,
    duplicates: usize,
    programs: usize,
    translated: usize,
    instructions: usize,
    structured: usize,
    vector: usize,
    guarded: usize,
    /// Guards that read a mask the pass cannot see into.
    opaque: usize,
    lane_branches: usize,
    uniform_branches: usize,
    tracked: usize,
    loaded: usize,
    built: usize,
    constant: usize,
    /// Descriptors and scalar accesses with a computed address term.
    dynamic: usize,
    scalar: usize,
    used: usize,
    /// Used-resource entries whose root parameter no descriptor traces
    /// to, by resource and root type.
    untraced_used: BTreeMap<String, usize>,
    /// Root parameters descriptors trace to that no used entry names.
    unlisted: usize,
    /// Vertex and pixel programs, and those whose I/O was raised.
    io_programs: usize,
    io_raised: usize,
    interpolated: usize,
    vertex_values: usize,
    /// Exports by target kind.
    exports: BTreeMap<&'static str, usize>,
    /// Exports still packed as f16 pairs after the export patch.
    compressed: usize,
    /// Vertex and pixel programs every earlier stage handled, and how far
    /// emission got with them.
    emit_programs: usize,
    emitted: usize,
    validated: usize,
    pipelines: usize,
    /// The same for compute programs.
    cs_programs: usize,
    cs_emitted: usize,
    cs_validated: usize,
    cs_pipelines: usize,
    /// The same for mesh programs.
    ms_programs: usize,
    ms_emitted: usize,
    ms_validated: usize,
    ms_pipelines: usize,
    /// Reason â†’ programs stopped by it, and the first one.
    failed: BTreeMap<String, (usize, String)>,
    /// With `--list`: one line per program and outcome.
    list: bool,
    lines: Vec<String>,
}

impl Tally {
    fn fail(&mut self, reason: String, example: impl FnOnce() -> String) {
        if self.list {
            let e = example();
            self.lines.push(format!("{e}  {reason}"));
            self.failed.entry(reason).or_insert((0, e)).0 += 1;
            return;
        }
        self.failed
            .entry(reason)
            .or_insert_with(|| (0, example()))
            .0 += 1;
    }

    fn merge(&mut self, other: Tally) {
        self.containers += other.containers;
        self.duplicates += other.duplicates;
        self.programs += other.programs;
        self.translated += other.translated;
        self.instructions += other.instructions;
        self.structured += other.structured;
        self.vector += other.vector;
        self.guarded += other.guarded;
        self.opaque += other.opaque;
        self.lane_branches += other.lane_branches;
        self.uniform_branches += other.uniform_branches;
        self.tracked += other.tracked;
        self.loaded += other.loaded;
        self.built += other.built;
        self.constant += other.constant;
        self.dynamic += other.dynamic;
        self.scalar += other.scalar;
        self.used += other.used;
        for (k, n) in other.untraced_used {
            *self.untraced_used.entry(k).or_default() += n;
        }
        self.unlisted += other.unlisted;
        self.io_programs += other.io_programs;
        self.io_raised += other.io_raised;
        self.interpolated += other.interpolated;
        self.vertex_values += other.vertex_values;
        self.compressed += other.compressed;
        self.emit_programs += other.emit_programs;
        self.emitted += other.emitted;
        self.validated += other.validated;
        self.pipelines += other.pipelines;
        self.cs_programs += other.cs_programs;
        self.cs_emitted += other.cs_emitted;
        self.cs_validated += other.cs_validated;
        self.cs_pipelines += other.cs_pipelines;
        self.ms_programs += other.ms_programs;
        self.ms_emitted += other.ms_emitted;
        self.ms_validated += other.ms_validated;
        self.ms_pipelines += other.ms_pipelines;
        for (k, n) in other.exports {
            *self.exports.entry(k).or_default() += n;
        }
        self.lines.extend(other.lines);
        for (reason, (n, example)) in other.failed {
            self.failed.entry(reason).or_insert((0, example)).0 += n;
        }
    }
}

/// Emitted shaders by label, shared between threads.
type Kept = std::sync::Arc<Mutex<Vec<(String, emit::HostShader)>>>;

/// The optional checks after emission, one set per thread.
struct Checks {
    /// Shaders named in `VICTORY_PAIRS` (`vs+ps,...`, label substrings),
    /// kept to build those pipelines after the walk.
    keep: Option<Kept>,
    validator: Option<Validator>,
    host: Option<(Host, emit::HostShader)>,
}

/// `translate --warm <file>`: the containers whose hash the file names are
/// translated into the run's shader cache, on `jobs` threads; nothing is
/// made on the GPU. A run of the title then finds them there instead of
/// translating each at its first use.
pub fn warm(paths: Vec<PathBuf>, file: &Path, jobs: Option<usize>) -> Result<()> {
    // `--warm all`: every container found, whatever its hash.
    let all = file.as_os_str() == "all";
    let mut wanted: HashSet<String> = HashSet::new();
    if !all {
        let text = std::fs::read_to_string(file)?;
        for line in text.lines() {
            for word in line.split(|c: char| !c.is_ascii_hexdigit()) {
                if word.len() == 16 {
                    wanted.insert(word.to_ascii_lowercase());
                }
            }
        }
        anyhow::ensure!(!wanted.is_empty(), "no 16-digit shader hash in {}", file.display());
    }
    // `VICTORY_WARM_SECONDS=<n>`: stop taking new shaders after n seconds
    // (what is done stays in the cache; the next warm-up goes on from there).
    let limit = std::env::var("VICTORY_WARM_SECONDS").ok().and_then(|v| v.trim().parse::<u64>().ok());
    let cfg = victory_core::Config::load()?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let paths = crate::default_paths(paths)?;
    let threads = jobs.unwrap_or(4).max(1);
    let began = std::time::Instant::now();
    let done = Mutex::new(HashSet::new());
    let counts = [const { AtomicUsize::new(0) }; 5];
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let Some(bytes) = job.bytes() else {
                                continue;
                            };
                            let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
                            if limit.is_some_and(|n| began.elapsed().as_secs() >= n) {
                                counts[3].fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                            if (!all && !wanted.contains(&hash)) || !lock(&done).insert(hash) {
                                continue;
                            }
                            let n = counts[4].fetch_add(1, Ordering::Relaxed) + 1;
                            if n.is_multiple_of(1000) {
                                println!("warm-up      {n} shaders so far, {:.0} s", began.elapsed().as_secs_f64());
                            }
                            let which = match victory_hle::modules::d3d12x::warm_shader(&bytes) {
                                Ok(true) => 0,
                                Ok(false) => 1,
                                Err(_) => 2,
                            };
                            counts[which].fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
        }
    }
    let [translated, there, failed] = [0, 1, 2].map(|i| counts[i].load(Ordering::Relaxed));
    let asked = if all { "all".to_owned() } else { wanted.len().to_string() };
    let stopped = if counts[3].load(Ordering::Relaxed) > 0 { " (stopped at the time limit)" } else { "" };
    println!(
        "warm-up      {asked} hashes asked, {} found: {translated} translated now, {there} in the cache already, {failed} do not translate; {:.1} s on {threads} threads{stopped}",
        translated + there + failed,
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

pub fn run(
    paths: Vec<PathBuf>,
    validate: bool,
    pipelines: bool,
    list: bool,
    jobs: Option<usize>,
) -> Result<()> {
    // Dumped shaders and validator reports are game-derived (rule #1).
    if let Some(dir) = std::env::var_os("VICTORY_EMIT_DUMP") {
        victory_core::ensure_outside_repo(Path::new(&dir))?;
    }
    let paths = crate::default_paths(paths)?;
    // `VICTORY_HOST_MAX_WAVE=32`: translate as for a host whose waves have
    // at most 32 lanes (as the runtime does on such a card).
    if let Some(n) = std::env::var("VICTORY_HOST_MAX_WAVE").ok().and_then(|v| v.parse().ok()) {
        victory_shader::emit::set_host_max_wave(n);
    }
    // `VICTORY_HOST_RDNA=1`: as for an AMD RDNA card (`VICTORY_RDNA_FLOAT`).
    victory_shader::emit::set_host_rdna(std::env::var_os("VICTORY_HOST_RDNA").is_some_and(|v| v == "1"));
    let dll = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(dll.as_deref()).map_err(anyhow::Error::msg)?;
        println!(
            "validator    {}",
            dll.as_ref()
                .map_or("dxil.dll".into(), |p| p.display().to_string())
        );
    }
    if pipelines {
        Host::new(false).map_err(anyhow::Error::msg)?;
    }
    let pairs: Vec<(String, String)> = std::env::var("VICTORY_PAIRS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('+'))
        .map(|(v, p)| (v.trim().to_owned(), p.trim().to_owned()))
        .collect();
    let kept = std::sync::Arc::new(Mutex::new(Vec::new()));
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let seen = Mutex::new(HashSet::new());
    let total = Mutex::new(Tally::default());
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        let mut t = Tally {
                            list,
                            ..Tally::default()
                        };
                        let mut checks = Checks {
                            keep: (!pairs.is_empty()).then(|| kept.clone()),
                            validator: validate
                                .then(|| Validator::load(dll.as_deref()).ok())
                                .flatten(),
                            host: pipelines
                                .then(|| Host::new(false).ok().map(|h| (h, host::stub_ps())))
                                .flatten(),
                        };
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            translate(job, entry.path(), &seen, &mut t, &mut checks);
                        }
                        lock(&total).merge(t);
                    });
                }
            });
        }
    }
    let t = total.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "containers   {} ({} duplicates skipped)",
        t.containers, t.duplicates
    );
    println!(
        "programs     {} translated of {} ({} IR instructions)",
        t.translated, t.programs, t.instructions
    );
    println!(
        "structured   {} of {} ({} vector instructions, {} guarded, {} on opaque masks; \
         branches {} per lane, {} uniform)",
        t.structured,
        t.translated,
        t.vector,
        t.guarded,
        t.opaque,
        t.lane_branches,
        t.uniform_branches
    );
    println!(
        "resources    {} of {} tracked (descriptors {} loaded, {} built, {} constant; \
         {} scalar accesses; {} with a computed term)",
        t.tracked, t.translated, t.loaded, t.built, t.constant, t.scalar, t.dynamic
    );
    println!(
        "  used-resource entries {}: {} not traced {:?}; {} traced parameters not listed",
        t.used,
        t.untraced_used.values().sum::<usize>(),
        t.untraced_used,
        t.unlisted
    );
    println!(
        "I/O          {} of {} vertex and pixel programs raised ({} interpolations, \
         {} vertex values; exports {:?}, {} still f16 pairs)",
        t.io_raised, t.io_programs, t.interpolated, t.vertex_values, t.exports, t.compressed
    );
    println!(
        "DXIL         {} emitted of {} vertex and pixel programs; {} validated, {} pipelines",
        t.emitted, t.emit_programs, t.validated, t.pipelines
    );
    println!(
        "             {} emitted of {} compute programs; {} validated, {} pipelines",
        t.cs_emitted, t.cs_programs, t.cs_validated, t.cs_pipelines
    );
    println!(
        "             {} emitted of {} mesh programs; {} validated, {} pipelines",
        t.ms_emitted, t.ms_programs, t.ms_validated, t.ms_pipelines
    );
    if !pairs.is_empty() {
        let host = Host::new(false).map_err(anyhow::Error::msg)?;
        let kept = lock(&kept);
        let find = |name: &str| kept.iter().find(|(l, _)| l.contains(name));
        for (v, p) in &pairs {
            let made = match (find(v), find(p)) {
                (Some((_, vs)), Some((_, ps))) => if vs.stage == HwStage::Ms {
                    host.mesh_pipeline(vs, ps)
                } else {
                    host.pipeline(vs, ps)
                }
                .map(|_| "pipeline created".to_owned())
                .unwrap_or_else(|e| e),
                _ => "not emitted".to_owned(),
            };
            println!("pair {v} + {p}: {made}");
        }
    }
    let mut lines = t.lines;
    lines.sort();
    for l in lines {
        println!("{l}");
    }
    let mut failed: Vec<_> = t.failed.into_iter().collect();
    failed.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    for (reason, (n, example)) in failed {
        println!("  {n:>7}  {reason}  (e.g. {example})");
    }
    Ok(())
}

/// Every shader found into the cache runs translate from.
pub fn precompile(paths: Vec<PathBuf>, jobs: Option<usize>) -> Result<()> {
    let cfg = victory_core::Config::load()?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let paths = crate::default_paths(paths)?;
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let started = std::time::Instant::now();
    let seen = Mutex::new(HashSet::new());
    let done = Arc::new(AtomicUsize::new(0));
    let processed = Arc::new(AtomicUsize::new(0));
    let _progress = crate::progress::Heartbeat::start("shader translation", Arc::clone(&processed), None);
    let failed = Mutex::new(BTreeMap::<String, (usize, String)>::new());
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let Some(bytes) = job.bytes() else { continue };
                            let hash = blake3::hash(&bytes);
                            if !lock(&seen).insert(hash) {
                                continue;
                            }
                            match victory_hle::modules::d3d12x::precompile(&bytes) {
                                Ok(_) => {
                                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                                    if n.is_multiple_of(1000) {
                                        println!("{n} shaders in the cache, {:.0} s", started.elapsed().as_secs_f64());
                                    }
                                }
                   -tçKh‘éì¶»§q«^tËš\×Ø\ØÚZWØ[[[Y\šXÊ
H
˜ÈOH	×ÉÊBˆZÙJÌ
Bˆ˜ÛÛXİ

NÂˆ]ÈHİ™œÎ˜Ü™X]WÙ\—Ø[
\ŠNÂˆ]ÈHİ™œÎÜš]Jİœ]”]›™]Ê\ŠKš›Ú[Š›Ü›X]JÛ˜[Y_KÚ\ÚK˜Ù[ŠJK	˜]\ÖË‹—JNÂˆBˆBˆYˆ[ØÚÊÙY[ŠKš[œÙ\
ÛÙJHÂˆ™\XØ]\È
ÏHNÂˆYˆ›\İÂˆ›[™\Ëœ\Ú
›Ü›X]JßH\XØ]H‹^[\J
JJNÂˆBˆ™]\›ÂˆBˆ]›ÙÜ˜[\ÈHX]Ú˜]]™WÜ›ÙÜ˜[\Ê[
HÂˆÚÊ
HOˆˆ\œŠJHOˆ™]\›ˆ™˜Z[
K×Üİš[™Ê
K^[\JKˆNÂˆËÈ’PÕÔ–WÑRSÑSTO\˜ˆHš\œİÈÛÛZ[™\œÈÙˆXXÚ˜Z[\™H™X\ÛÛ‹\ÈH]BˆËÈ\È[H
˜Ù[
KÈÛÜšÈÛˆH˜[œÛ]ÜˆØ\Ù™›[™Bˆ][\Hİ™[˜\—ÛÜÊ•’PÕÔ–WÑRSÑSTŠNÂˆ]™Y›Ü™NˆÜ[Û•™YSX\İš[™Ë\Ú^™OˆH[\˜\×Ü™YŠ
K›X\
ß™˜Z[Yš]\Š
K›X\

ËŠ_
Ë˜ÛÛ™J
K‹Œ
JK˜ÛÛXİ

JNÂˆ˜[œÛ]WÜ›ÙÜ˜[\Ê	˜ÛÛZ[™\‹›ÙÜ˜[\Ë	™^[\KÚXÚÜÊNÂˆYˆ]
ÛÛYJ\ŠKÛÛYJ™Y›Ü™JJHH
[\™Y›Ü™JHÂˆ›Üˆ
™X\ÛÛ‹
‹ÊJH[ˆ	™˜Z[YÂˆ]Ø\ÈH™Y›Ü™K™Ù]
™X\ÛÛŠK˜ÛÜYY

K[Ü˜\ÛÜŠ
NÂˆYˆ
›ˆˆØ\È	‰ˆØ\ÈÈÂˆ]İ[Nˆİš[™ÈH™X\ÛÛ‹˜Ú\œÊ
K›X\
ßYˆËš\×Ø\ØÚZWØ[[[Y\šXÊ
HÈÈH[ÙHÈ	×ÉÈJKZÙJŒ
K˜ÛÛXİ

NÂˆ]ÈHİ™œÎ˜Ü™X]WÙ\—Ø[
	™\ŠNÂˆ]ÈHİ™œÎÜš]Jİœ]”]›™]Ê	™\ŠKš›Ú[Š›Ü›X]JÜİ[_WŞİØ\ßK˜Ù[ŠJK	˜]\ÖË‹—JNÂˆBˆBˆBŸB‚™›ˆ˜[œÛ]WÜ›ÙÜ˜[\ÊÛÛZ[™\ˆ	ÛÛZ[™\‹›ÙÜ˜[\Îˆ™XÏ˜]]™T›ÙÜ˜[O‹^[\Nˆ	™[ˆ›Š
HOˆİš[™Ëˆ	›]][KÚXÚÜÎˆ	›]]ÚXÚÜÊHÂˆ›Üˆ[ˆ›ÙÜ˜[\ÈÂˆœ›ÙÜ˜[\È
ÏHNÂˆX]ÚšXİÜWÜÚY\œÜ[˜Z[
	œ
HÂˆÚÊ›ÙÜ˜[JHOˆÂˆ˜[œÛ]Y
ÏHNÂˆš[œİXİ[ÛœÈ
ÏH›ÙÜ˜[K˜›ØÚÜËš]\Š
K›X\
Ÿ‹š[œİË›[Š
JKœİ[N\Ú^™OŠ
NÂˆËÈ\‹[[™H\ØÜš\ÜœÈ\™H˜XÙYÛˆH\‹[[™H›Ü›NÈ]ÂˆËÈ˜Z[\™H\È\İYY\ˆH™\Ûİ\˜Ù\ÉÈ[™KÓÉÜË‚ˆ]İXİ\™YHİXİ\™NœİXİ\™J	œ›ÙÜ˜[JNÂˆ][™\ÈHİXİ\™Y˜\×Ü™YŠ
K›ÚÊ
NÂˆ]™\ÈHX]Ú™\Ûİ\˜ÙN˜XÚÊ	œ›ÙÜ˜[K	œ›^[İ]œİYÙK[™\ÊHÂˆÚÊŠHOˆÂˆ[WÜ™\Ûİ\˜Ù\Ê	œ	œ‹
NÂˆÛÛYJŠBˆBˆ\œŠÚY\‘\œ›Ü•[œİ\ÜYÈÙ™œÙ]Ú]JHOˆÂˆ™˜Z[
›Ü›X]Jœ™\Ûİ\˜Ù\ÎˆİÚ]HŠKÂˆ›Ü›X]JßHÎßH]ÛÙ™œÙ]ˆŞH‹^[\J
KœİYÙJBˆJNÂˆ›Û™BˆBˆ\œŠJHOˆÂˆ™˜Z[
K×Üİš[™Ê
K›Ü›X]JßHÎßH‹^[\J
KœİYÙJJNÂˆ›Û™BˆBˆNÂˆ]Ü˜\XÜÈHX]Ú\ÈJœİYÙKÔİYÙN•œÈÔİYÙN”ÊNÂˆ]ÛÛ\]HHœİYÙHOHÔİYÙNÜÎÂˆ]]]˜Z\ÙYH›Û™NÂˆYˆÜ˜\XÜÈÛÛ\]HœİYÙHOHÔİYÙN“\ÈÂˆš[×Ü›ÙÜ˜[\È
ÏH\Ú^™N™œ›ÛJÜ˜\XÜÊNÂˆX]Ú[Îœ˜Z\ÙJ	œ›ÙÜ˜[K	œ
HÂˆÚÊŠHOˆÂˆYˆÜ˜\XÜÈÂˆ[WÚ[Ê	œ‹
NÂˆBˆ˜Z\ÙYHÛÛYJŠNÂˆBˆ\œŠÚY\‘\œ›Ü•[œİ\ÜYÈÙ™œÙ]Ú]JHOˆˆ™˜Z[
›Ü›X]J’KÓÎˆİÚ]HŠKÂˆ›Ü›X]JßHÎßH]ÛÙ™œÙ]ˆŞH‹^[\J
KœİYÙJBˆJKˆ\œŠJHOˆ™˜Z[
K×Üİš[™Ê
K›Ü›X]JßHÎßH‹^[\J
KœİYÙJJKˆBˆBˆ]İXİ\™YHX]ÚİXİ\™YÂˆÚÊÊHOˆÂˆ[WÜİXİ\™Y
	œ›ÙÜ˜[K	œË
NÂˆÛÛYJÊBˆBˆ\œŠJHOˆÂˆ]™X\ÛÛˆHX]ÚHÂˆÚY\‘\œ›Ü•[œİ\ÜYÈÚ]‹ˆHOˆ›Ü›X]JœİXİ\™NˆİÚ]HŠKˆÚY\‘\œ›Ü’\ØHÈ™X\ÛÛ‹‹ˆHOˆ›Ü›X]JœİXİ\™NˆÜ™X\ÛÛŸHŠKˆHOˆK×Üİš[™Ê
KˆNÂˆ™˜Z[
™X\ÛÛ‹›Ü›X]JßHÎßH‹^[\J
KœİYÙJJNÂˆ›Û™BˆBˆNÂˆYˆ]
ÛÛYJŠKÛÛYJJKÛÛYJÊJHH
™\Ë˜Z\ÙYİXİ\™Y
HÂˆ]X™[H›Ü›X]JßHÎßH‹^[\J
KœİYÙJNÂˆ
˜Ûİ[\ŠœİYÙK
H
ÏHNÂˆX]Ú[Z]™[Z]
ÛÛZ[™\‹	œ	œ›ÙÜ˜[K	œË	šK	œŠHÂˆÚÊÚY\ŠHOˆÂˆÙ[œİ\×Û[™J	›X™[

K	œ	œ›ÙÜ˜[K	œÚY\ŠNÂˆ
˜Ûİ[\ŠœİYÙKJH
ÏHNÂˆÚXÚÊÚY\‹ÚXÚÜËX™[
NÂˆBˆ\œŠÚY\‘\œ›Ü•[œİ\ÜYÈÙ™œÙ]Ú]JHOˆˆ™˜Z[
›Ü›X]J™[Z]ˆİÚ]HŠKÂˆ›Ü›X]JßH]ÛÙ™œÙ]ˆŞH‹X™[

JBˆJKˆ\œŠJHOˆ™˜Z[
›Ü›X]J™[Z]ˆÙ_HŠKX™[
KˆBˆBˆBˆ\œŠJHOˆÂˆ]™X\ÛÛˆHX]ÚHÂˆÚY\‘\œ›Ü•[œİ\ÜYÈÚ]‹ˆHOˆ›Ü›X]J[œİ\ÜYˆİÚ]HŠKˆHOˆK×Üİš[™Ê
KˆNÂˆ™˜Z[
™X\ÛÛ‹›Ü›X]JßHÎßH‹^[\J
KœİYÙJJNÂˆBˆBˆBŸB‚‹ËËÈ’PÕÔ–WÔÒQT—ĞÑS”ÕTÏOš[O˜ˆÛ™H[™H\ˆ[Z]Y›ÙÜ˜[K\[™Y‚‹ËËÈ]ÈX™[HÛÛœÛÛH›ÙÜ˜[IÜÈ[œİXİ[ÛœÈH[˜ÛÙ[™ÈÛ\ÜÈ
B‹ËËÈİ]XÈÛİ[ÙˆHÚÛH›ÙÜ˜[K›İÙˆÛ™H™XY	ÜÈ]
K[™B‹ËËÈÜİ[Ù[IÜÈ[œİXİ[ÛœÈHÚ[™
[Z]˜Ù[œİ\Î’ÒS‘Ø
K‚™›ˆÙ[œİ\×Û[™JX™[ˆ	œİ‹˜]]™Nˆ	“˜]]™T›ÙÜ˜[Kˆ	š\”›ÙÜ˜[KÚY\ˆ	™[Z]’ÜİÚY\ŠHÂˆ\ÙHİš[Î•Üš]NÂˆ\ÙHšXİÜWÜÚY\™ÙL‘šY[ÎÂˆİ]XÈÕUˆİœŞ[˜Î“Û˜ÙSØÚÏÜ[Û]]^İ™œÎ‘š[OˆHİœŞ[˜Î“Û˜ÙSØÚÎ›™]Ê
NÂˆ]ÛÛYJİ]
HHÕU™Ù]ÛÜ—Ú[š]
Âˆ]]Hİ™[˜\—ÛÜÊ•’PÕÔ–WÔÒQT—ĞÑS”ÕTÈŠOÎÂˆ]š[HHİ™œÎ“Ü[“Ü[ÛœÎ›™]Ê
K˜Ü™X]JYJK˜\[™
YJK›Ü[Š]
K›ÚÊ
OÎÂˆÛÛYJ]]^›™]Êš[JJBˆJH[ÙHÂˆ™]\›ÂˆNÂˆ]ÛÛYJÙ[œİ\ÊHH[Z]˜Ù[œİ\ÎZÙJ	œÚY\‹™[
H[ÙHÂˆ™]\›ÂˆNÂˆËÈİ[™XİÜ‹ØØ[\‹\ØÜš\ÜˆØYËY™™\ˆ[™Y[[ÜK[XYÙKËÛÛ›Ûİ\‚ˆ]]]ÛÛœÛÛHHÌLÌÈWNÂˆ›Üˆ[œİ[ˆ˜›ØÚÜËš]\Š
K™›]ÛX\
Ÿ	˜‹š[œİÊHÂˆÛÛœÛÛVÌH
ÏHNÂˆ]ÈHX]Ú	š[œİ™šY[ÈÂˆšY[Î•˜[JÊHOˆKˆšY[Î”ÛÜÈ‹ˆHOˆ‹ˆšY[Î”ÛY[HÈ‹ˆHOˆËˆšY[ÎY™™\ˆÈ‹ˆHšY[Î‘›]È‹ˆHOˆˆšY[Î’[XYÙHÈ‹ˆHOˆKˆšY[Î‘ÈÈ‹ˆHOˆ‹ˆšY[Î”ÛÜÈ‹ˆHOˆËˆÈOˆˆNÂˆÛÛœÛÛVÚ×H
ÏHNÂˆBˆ]]][™HH›Ü›X]JÛX™[WØ]™M^ßH‹N™œ›ÛJ˜]]™KØ]™M
JNÂˆ›Üˆ
˜[YKŠH[ˆÈ˜×İİ[‹˜×İ˜[H‹˜×ÜÛÜ‹˜×ÜÛY[H‹˜×ØY™™\ˆ‹˜×Ú[XYÙH‹˜×ÙÈ‹˜×ÜÛÜ‹˜×Ûİ\ˆ—Kš]\Š
Kš\
ÛÛœÛÛJHÂˆ[™Kœ\ÚÜİŠ	™›Ü›X]J—Û˜[Y_O^ÛŸHŠJNÂˆBˆ›Üˆ
˜[YKŠH[ˆ[Z]˜Ù[œİ\Î’ÒS‘Ëš]\Š
Kš\
Ù[œİ\Ë˜Ûİ[ÊHÂˆ[™Kœ\ÚÜİŠ	™›Ü›X]J—Û˜[Y_O^ÛŸHŠJNÂˆBˆ[™Kœ\Ú
	×‰ÊNÂˆ]ÈHØÚÊİ]
KÜš]WØ[
[™K˜\×Ø]\Ê
JNÂŸB‚‹ËËÈ˜[Y]\È[ˆ[Z]YÚY\ˆYˆ\ÚÙYË‚™›ˆÚXÚÊˆ]]ÚY\ˆ[Z]’ÜİÚY\‹ˆˆ	›]][KˆÚXÚÜÎˆ	›]]ÚXÚÜËˆX™[ˆ[\›Š
HOˆİš[™ËŠHÂˆYˆ]ÛÛYJÙY\
HH	˜ÚXÚÜËšÙY\ÂˆØÚÊÙY\
Kœ\Ú

X™[

KÚY\‹˜ÛÛ™J
JJNÂˆBˆËÈÚ]K[\İˆH\ÚÙˆH[Ù[H[™ÙˆÚ]HÜİš[™È›Üˆ]ˆËÈÈÚİÈÚXÚÚY\œÈHÚ[™ÙHÈH˜[œÛ]ÜˆİXÚ\Ë‚ˆYˆ›\İÂˆ]\ÚH›ZÙLÎš\Ú
›Ü›X]JÜÚY\ßHŠK˜\×Ø]\Ê
JK×Ú^

NÂˆ›[™\Ëœ\Ú
›Ü›X]JßH[Z]YßH‹X™[

K	š\ÚË‹ŒM—JJNÂˆBˆËÈ’PÕÔ–WÑSRUÑSTÚ]K[\İˆ]™\H[Z]YÚY\ˆ\ÈHš[K‚ˆYˆ›\İˆ	‰ˆ]ÚÊ\ŠHHİ™[˜\Š•’PÕÔ–WÑSRUÑSTŠBˆÂˆ]˜[YNˆİš[™ÈHX™[

Bˆ˜Ú\œÊ
Bˆ›X\
ßYˆËš\×Ø\ØÚZWØ[[[Y\šXÊ
HÈÈH[ÙHÈ	×ÉÈJBˆ˜ÛÛXİ

NÂˆ]ÈHİ™œÎÜš]Jˆ›Ü›X]JÙ\ŸKŞßK™[‹	›˜[YVÛ˜[YK›[Š
KœØ]\˜][™×ÜİXŠL
K‹—JKˆ	œÚY\‹™[ˆ
NÂˆBˆYˆ]ÛÛYJ
İX—ÜÊJHH	˜ÚXÚÜËšÜİÂˆ]XYHHX]ÚÚY\‹œİYÙHÂˆÔİYÙN•œÈOˆœ\[[™J	œÚY\‹İX—ÜÊK›X\
›Ü
KˆÔİYÙNÜÈOˆ˜ÛÛ\]WÜ\[[™J	œÚY\ŠK›X\
›Ü
KˆÔİYÙN“\ÈOˆ›Y\ÚÜ\[[™J	œÚY\‹İX—ÜÊK›X\
›Ü
KˆÈOˆÜİœİX—İœÊ	œÚY\ŠK˜[™İ[Šœßœ\[[™J	œË	œÚY\ŠK›X\
›Ü
JKˆNÂˆX]ÚXYHÂˆÚÊ

JHOˆÂˆ
˜Ûİ[\ŠÚY\‹œİYÙKÊH
ÏHNÂˆYˆ›\İÂˆ›[™\Ëœ\Ú
›Ü›X]JßH\[[™HÜ™X]Y‹X™[

JJNÂˆBˆBˆ\œŠJHOˆ™˜Z[
›Ü›X]Jœ\[[™NˆÙ_HŠK	›X™[
KˆBˆBˆ]ÛÛYJŠHHÚXÚÜË˜[Y]Ü‹˜\×Û]]

H[ÙHÂˆYˆ›\İ	‰ˆÚXÚÜËšÜİš\×Û›Û™J
HÂˆ›[™\Ëœ\Ú
›Ü›X]JßH[Z]Y‹X™[

JJNÂˆBˆ™]\›ÂˆNÂˆX]Ú‹˜[Y]J	›]]ÚY\‹™[
HÂˆÚÊ

JHOˆÂˆ
˜Ûİ[\ŠÚY\‹œİYÙKŠH
ÏHNÂˆYˆ›\İÂˆ›[™\Ëœ\Ú
›Ü›X]JßH˜[Y]Y‹X™[

JJNÂˆBˆBˆ\œŠ^
HOˆÂˆ]š\œİH^ˆ›[™\Ê
Bˆ™š[™
˜ÛÛZ[œÊ™\œ›ÜˆŠJBˆ[Ü˜\ÛÜŠ^›[™\Ê
K›™^

K[Ü˜\ÛÜŠˆŠJBˆ×ÛİÛ™Y

NÂˆYˆ]ÚÊ\ŠHHİ™[˜\Š•’PÕÔ–WÑSRUÑSTŠHÂˆ]ˆHˆ™˜Z[Yˆ™Ù]
	™›Ü›X]J˜[Y]ÜˆÙš\œİHŠJBˆ›X\ÛÜŠŸ‹Œ
NÂˆYˆˆÈÂˆ]˜[YHH›Ü›X]JˆÙ\ŸKŞßWŞÛŸH‹ˆš\œİˆ˜Ú\œÊ
Bˆ™š[\ŠÚ\š\×Ø\ØÚZWØ[[[Y\šXÊBˆZÙJ
Bˆ˜ÛÛXİİš[™ÏŠ
Bˆ
NÂˆ]ÈHİ™œÎÜš]J›Ü›X]JÛ˜[Y_K™[ŠK	œÚY\‹™[
NÂˆ]ÈHİ™œÎÜš]J›Ü›X]JÛ˜[Y_KŠK›Ü›X]JßWİ^H‹X™[

JJNÂˆBˆBˆ™˜Z[
›Ü›X]J˜[Y]ÜˆÙš\œİHŠKX™[
NÂˆBˆBŸB‚‹ËËÈ[Z\ÜÚ[ÛˆÛİ[ÈÙˆİYÙX	ÜÈÚ[™ˆ›ÙÜ˜[\ËH[Z]Yˆ˜[Y]Y‹ËËÈÈ\[[™\Ë‚™›ˆÛİ[\Šˆ	›]][KİYÙNˆÔİYÙKÎˆ\Ú^™JHOˆ	›]]\Ú^™HÂˆ]ØK‹ËHHX]ÚİYÙHÂˆÔİYÙNÜÈOˆÂˆ	›]]˜Ü×Ü›ÙÜ˜[\Ëˆ	›]]˜Ü×Ù[Z]Yˆ	›]]˜Ü×İ˜[Y]Yˆ	›]]˜Ü×Ü\[[™\ËˆKˆÔİYÙN“\ÈOˆÂˆ	›]]›\×Ü›ÙÜ˜[\Ëˆ	›]]›\×Ù[Z]Yˆ	›]]›\×İ˜[Y]Yˆ	›]]›\×Ü\[[™\ËˆKˆÈOˆÂˆ	›]]™[Z]Ü›ÙÜ˜[\Ëˆ	›]]™[Z]Yˆ	›]]˜[Y]Yˆ	›]]œ\[[™\ËˆKˆNÂˆØK‹ËKš[×Ú]\Š
K›
ÊK™^Xİ
ŒÈÈŠBŸB‚™›ˆ[WÚ[Êˆ	š[Î’[Ëˆ	›]][JHÂˆš[×Ü˜Z\ÙY
ÏHNÂˆ›Üˆ
ËJH[ˆ	œ‹š[\œÈÂˆX]ÚHÂˆ[Î’[\œ’[\œÛ]YÈ‹ˆHOˆš[\œÛ]Y
ÏHKˆ[Î’[\œ•™\^È‹ˆHOˆ™\^İ˜[Y\È
ÏHKˆ[Î’[\œ•ÙZYÚYÈ‹ˆHOˆš[\œÛ]Y
ÏHKˆBˆBˆ›ÜˆH[ˆ	œ‹™^ÜÈÂˆ]Ú[™HX]ÚK\™Ù]Âˆ[Î•\™Ù]ÛÛÜŠÊHOˆ˜ÛÛÜˆ‹ˆ[Î•\™Ù]‘\Oˆ™\‹ˆ[Î•\™Ù]“[Oˆ›[‹ˆ[Î•\™Ù]”ÜÚ][ÛŠÊHOˆœÜÚ][Ûˆ‹ˆ[Î•\™Ù]”\˜[HÈ‹ˆHOˆœ\˜[H‹ˆ[Î•\™Ù]•[œ™XYOˆ[œ™XY\˜[H‹ˆ[Î•\™Ù]”š[Z]]™HOˆœš[Z]]™H‹ˆ[Î•\™Ù]”š[Z]]™T\˜[HÈ‹ˆHOˆœš[Z]]™H\˜[H‹ˆNÂˆ
™^ÜË™[JÚ[™
K›Ü—ÙY˜][

H
ÏHNÂˆ˜ÛÛ\™\ÜÙY
ÏH\Ú^™N™œ›ÛJK˜ÛÛ\™\ÜÙY
NÂˆBŸB‚™›ˆ[WÜ™\Ûİ\˜Ù\Êˆ	“˜]]™T›ÙÜ˜[Kˆ	œ™\Ûİ\˜ÙN”™\Ûİ\˜Ù\Ëˆ	›]][JHÂˆ˜XÚÙY
ÏHNÂˆœØØ[\ˆ
ÏH‹œØØ[\‹›[Š
NÂˆ™[˜[ZXÈ
ÏH‹œØØ[\‹š]\Š
K™š[\ŠßËŒK™[˜[ZXËš\×ÜÛÛYJ
JK˜Ûİ[

NÂˆ]Y™\ÜÈHØY‹œØØ[\‹š]\Š
K™š[™
ßËŒOHØY
K›X\
ßËŒJNÂˆ]]]˜XÙYH\ÚÙ]›™]Ê
NÂˆ›ÜˆXYˆ[ˆ‹™\ØÜš\ÜœËš]\Š
K™›]ÛX\
œÛİ\˜ÙK›X]™\Ê
JHÂˆ]HHX]Ú
›XYˆÂˆ™\Ûİ\˜ÙN”Ûİ\˜ÙN“ØYYÈØY‹ˆH™\Ûİ\˜ÙN”Ûİ\˜ÙN‘™]ÚYÈØY‹ˆHOˆÂˆ›ØYY
ÏHNÂˆY™\ÜÊØY
BˆBˆ™\Ûİ\˜ÙN”Ûİ\˜ÙNZ[ÈY™\ÜË‹ˆHOˆÂˆ˜Z[
ÏHNÂˆ™[˜[ZXÈ
ÏH\Ú^™N™œ›ÛJY™\ÜË™[˜[ZXËš\×ÜÛÛYJ
JNÂˆÛÛYJY™\ÜÊBˆBˆ™\Ûİ\˜ÙN”Ûİ\˜ÙNÛÛœİ[
ÊHOˆÂˆ˜ÛÛœİ[
ÏHNÂˆ›Û™BˆBˆ™\Ûİ\˜ÙN”Ûİ\˜ÙN”HÈ‹ˆBˆ™\Ûİ\˜ÙN”Ûİ\˜ÙN”Ù[XİÈ‹ˆBˆ™\Ûİ\˜ÙN”Ûİ\˜ÙN“[™\ÈÈ‹ˆBˆ™\Ûİ\˜ÙN”Ûİ\˜ÙN“[™THÈ‹ˆHOˆÂˆ[œ™XXÚX›HJ›X]™\È\™H›È\ËÙ[XİÈÜˆ\‹[[™HÚÚXÙ\ÈŠBˆBˆNÂˆËÈX\ÈÛ[˜[ZXÈ™\Ûİ\˜Ù\ËÚXÚ›È\ÙY[H\İÎÈÛÙBˆËÈX›\È\™H›È›Ûİ\˜[Y]\‹‚ˆYˆ]ÛÛYJJHHBˆ	‰ˆKœ\˜[HOH™\Ûİ\˜ÙNÓÑBˆ	‰ˆ[X]Ú\ÈJˆ›^[İ]ØKœ\˜[WKœ›Ûİˆ›Ûİ\N”™\Ûİ\˜ÙRX\›Ûİ\N”Ø[\\’X\ˆ
BˆÂˆ˜XÙYš[œÙ\
›^[İ]ØKœ\˜[WK\Ù\—Ù]JNÂˆBˆBˆËÈ›ÛİÛÛœİ[È\™H\İY\ÈHĞ•‹™XYİ˜ZYÚœ›ÛHHÑÔœË‚ˆ˜XÙY™^[™
ˆ‹œ\˜[\Âˆš]\Š
Bˆ›X\
	ŠË\˜[KÊ_	œ›^[İ]Ü\˜[WJBˆ™š[\Šœ›ÛİOH›Ûİ\NÛÛœİ[ÊBˆ›X\
\Ù\—Ù]JKˆ
NÂˆ]\İYˆ\ÚÙ]NˆH\ÙYš]\Š
K›X\
_K\Ù\—Ù]JK˜ÛÛXİ

NÂˆ\ÙY
ÏH\ÙY›[Š
NÂˆËÈ[[YYX]HØ[\\œÈ\™H]\˜[È[ˆHÛÙNˆH\İ[˜İØ[\\‚ˆËÈ˜[Y\È
XÛÙY
H\™HX]ÚYYØZ[œİH\İY[šY\ËÚXÚÈ›İˆËÈØ^HÚXÚ˜[YH\ÈÚÜÙK‚ˆ]]]˜[Y\Îˆ™XÏ[Z]”İ]XÔØ[\\ˆH™XÎ›™]Ê
NÂˆ›Üˆ[ˆ‚ˆ™\ØÜš\ÜœÂˆš]\Š
Bˆ™š[\Šœ›ÛHOH™\Ûİ\˜ÙN”›ÛN”Ø[\\ŠBˆÂˆ›ÜˆXYˆ[ˆœÛİ\˜ÙK›X]™\Ê
HÂˆYˆ]™\Ûİ\˜ÙN”Ûİ\˜ÙNÛÛœİ[
ÛÜ™ÊHHXY‚ˆ	‰ˆ]ÚÊÊHHİLÌÈOWÙœ›ÛJ	ÛÜ™ÖË‹ÛÜ™Ë›[Š
K›Z[Š
WJBˆÂˆ]ÈH[Z]”İ]XÔØ[\\™œ›ÛWİÛÜ™ÊÊNÂˆYˆ]˜[Y\Ë˜ÛÛZ[œÊ	œÊHÂˆ˜[Y\Ëœ\Ú
ÊNÂˆBˆBˆBˆBˆËÈ[™Ú[™\ÈÙ[ˆXÛ\™H\]X[Ø[\\œÈ]Ù]™\˜[™YÚ\İ\œËÛÈ\]X[ˆËÈ˜[Y\ÈX^Hİ[™›ÜˆÙ]™\˜[[šY\Ë]™]™\ˆ[Ü™H˜[Y\È[‚ˆËÈ[šY\Ë‚ˆ][[YYX]HHˆ\ÙYˆš]\Š
Bˆ™š[\Š_Kœ›ÛİOH›Ûİ\N’[[YYX]TØ[\\ŠBˆ˜Ûİ[

NÂˆ]Ø[\\œ×ÛX]ÚH]˜[Y\Ëš\×Ù[\J
H	‰ˆ˜[Y\Ë›[Š
HH[[YYX]NÂˆ]X]ÚYHNˆ	‰šXİÜWÜÚY\•\ÙY™\Ûİ\˜Ù_ÂˆYˆKœ›ÛİOH›Ûİ\N’[[YYX]TØ[\\ˆÂˆØ[\\œ×ÛX]ÚˆH[ÙHÂˆ˜XÙY˜ÛÛZ[œÊ	K\Ù\—Ù]JBˆBˆNÂˆ›ÜˆH[ˆ\ÙYš]\Š
K™š[\Š_[X]ÚY
JJHÂˆ
[˜XÙYİ\ÙYˆ™[J›Ü›X]JÎßHšXHÎßH‹KšÚ[™Kœ›Ûİ
JBˆ›Ü—ÙY˜][

H
ÏHNÂˆBˆ[›\İY
ÏH˜XÙY™Y™™\™[˜ÙJ	›\İY
K˜Ûİ[

NÂŸB‚™›ˆ[WÜİXİ\™Y
›ÙÜ˜[Nˆ	š\”›ÙÜ˜[KÎˆ	œİXİ\™N”İXİ\™Yˆ	›]][JHÂˆœİXİ\™Y
ÏHNÂˆ›Üˆ
›ØÚËİX\™ÊH[ˆ›ÙÜ˜[K˜›ØÚÜËš]\Š
Kš\
	œË™İX\™ÊHÂˆ™XİÜˆ
ÏH›ØÚÂˆš[œİÂˆš]\Š
Bˆ™š[\Š_Kœ™XY
\”™YÎ”Ê\‘VPÊJKš\×ÜÛÛYJ
JBˆ˜Ûİ[

NÂˆ›Üˆ	™È[ˆİX\™Ëš]\Š
K™›][Š
HÂˆ™İX\™Y
ÏHNÂˆ]İ\ÜHË˜›ÛÛËœİ\Ü
ÊNÂˆ›Ü\]YH
ÏH\Ú^™N™œ›ÛJİ\Üš]\Š
K˜[J_X]Ú\ÈJK]ÛN“Ü\]YJÊJJJNÂˆBˆBˆ›Üˆ^][ˆ	œË™^]ÈÂˆYˆ][™Q^]œ˜[˜ÚÈÚ[‹‹ˆHH
™^]ÂˆYˆË˜›ÛÛÂˆœİ\Ü
Ú[ŠBˆš]\Š
Bˆ˜[
_X]Ú\ÈJK]ÛN•[šY›Ü›JÊJJBˆÂˆ[šY›Ü›WØœ˜[˜Ú\È
ÏHNÂˆH[ÙHÂˆ›[™WØœ˜[˜Ú\È
ÏHNÂˆBˆBˆBŸB‚™›ˆØÚÏŠNˆ	“]]^ŠHOˆİœŞ[˜Î“]]^İX\™	×ËˆÂˆK›ØÚÊ
K[Ü˜\ÛÜ—Ù[ÙJ_Kš[×Ú[›™\Š
JBŸB‚ˆÖØÙ™Ê\İ
WB›[Ù\İÈÂˆËËÈÚY\ˆ[\È\™HØ[YKY\š]™YÛÈH[\\™XİÜH[ˆH™\È\È™Y\ÙY‚ˆÖİ\İBˆ›ˆ[Z]Ù[\Ú[œÚYWÜ™\×Ú\×Ü™Y\ÙY

HÂˆËÈĞQ‘UNˆ›Èİ\ˆ\İ[ˆ\Èš[˜\HİXÚ\ÈH[š\›Û›Y[‚ˆ[œØY™HÈİ™[œÙ]İ˜\Š•’PÕÔ–WÑSRUÑST‹[ˆJĞT‘Ó×ÓPS’Q‘TÕÑTˆŠJHNÂˆ]Z\ÜÚ[™ÈHİ™[[\Ù\Š
Kš›Ú[ŠšXİÜK]˜[œÛ]K[›Ë\İXÚY\ˆŠNÂˆ]\œˆHİ\\œ[Š™XÈVÛZ\ÜÚ[™×K˜[ÙK˜[ÙK˜[ÙKÛÛYJJJK[Ü˜\Ù\œŠ
NÂˆËÈĞQ‘UNˆ\ÈX›İ™NÈ[œÙ]ÛÈH]\ˆ\İ	ÜÈ[˜\È›İ™Y\ÙY‚ˆ[œØY™HÈİ™[œ™[[İ™Wİ˜\Š•’PÕÔ–WÑSRUÑSTŠHNÂˆ\ÜÙ\JˆX]Ú\ÈJˆ\œ‹™İÛ˜Ø\İÜ™YŠ
KˆÛÛYJšXİÜWØÛÜ™N”ÛXŞQ\œ›Ü’[œÚYT™\ÈÈ‹ˆJBˆ
KˆÙ\œŸH‚ˆ
NÂˆBŸB