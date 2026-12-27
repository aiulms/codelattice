//! 并行解析 / 并行引用提取（含 FileStore 缓存）与串行基线的字节级等价性、
//! 缓存复用/重绑定、预算准入与重复运行确定性回归测试。
#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::graph::{
    inspect_cached_limits, AnalysisLimits, FileFacts, FileStore, ReuseStats,
};
use gitnexus_cangjie::project::CangjieProject;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 模拟生产磁盘 FileStore：按源码内容哈希命中，load 即登记准入 key，save 串行化整份 FileFacts。
#[derive(Default)]
struct MemoryFileStore {
    entries: HashMap<(PathBuf, u64), String>,
    current_keys: HashMap<PathBuf, u64>,
    save_order: Vec<PathBuf>,
}

impl MemoryFileStore {
    fn hash_source(source: &str) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in source.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }
}

impl FileStore for MemoryFileStore {
    fn begin(&mut self, _project: &CangjieProject) {
        self.current_keys.clear();
        self.save_order.clear();
    }

    fn load(&mut self, path: &Path, source: &str) -> Option<FileFacts> {
        let hash = Self::hash_source(source);
        self.current_keys.insert(path.to_path_buf(), hash);
        let raw = self.entries.get(&(path.to_path_buf(), hash))?;
        serde_json::from_str(raw).ok()
    }

    fn admits(&self, path: &Path) -> bool {
        self.current_keys.contains_key(path)
    }

    fn save(&mut self, path: &Path, unit: &FileFacts) {
        let Some(hash) = self.current_keys.get(path).copied() else {
            return;
        };
        if let Ok(raw) = serde_json::to_string(unit) {
            self.entries.insert((path.to_path_buf(), hash), raw);
            self.save_order.push(path.to_path_buf());
        }
    }
}

fn limits_with_parallel(max_parallel_parses: usize) -> AnalysisLimits {
    AnalysisLimits {
        max_file_bytes: 8 * 1024 * 1024,
        max_total_bytes: 512 * 1024 * 1024,
        max_parallel_parses,
        max_memory_bytes: 256 * 1024 * 1024,
    }
}

fn temp_root(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root =
        std::env::temp_dir().join(format!("cl-cj-parity-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn worker_rel(i: usize) -> String {
    let pkg = if i % 2 == 0 {
        format!("perfpar.w{}", i % 3)
    } else {
        format!("perfpar.other{}", i % 3)
    };
    format!("src/{}/mod{i}.cj", pkg.replace('.', "/"))
}

/// 构造多包、多文件、语法特征丰富的 Cangjie 工程，覆盖：
/// 跨文件导入、继承/extend/主构造器成员、局部函数、闭包捕获与参数遮蔽、
/// 解构/inout/var 改写、if-let/while-let/for/match/catch 模式绑定等。
fn build_rich_project(tag: &str) -> PathBuf {
    let root = temp_root(tag);
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname = \"perfpar\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
    );
    write_file(
        &root,
        "src/perfpar/lib/lib.cj",
        r#"package perfpar.lib

public open class Base {
    public var count: Int64
    public init(count: Int64) { this.count = count }
    public open func compute(x: Int64): Int64 { this.count + x }
}

public interface Runner {
    func run(): Int64
}

public class W <: Base {
    public init() { super(1) }
    public func foo(): Int64 { this.count }
}

public struct Point {
    public let x: Int64
    public let y: Int64
    public init(x: Int64, y: Int64) { this.x = x; this.y = y }
}

public enum Choice {
    | First(W)
    | Second(Int64)
}

extend W {
    public func extra(): Int64 { 7 }
}

public func makeW(): W { W() }
public func makePair(): (Int64, Int64) { (1, 2) }
public func touch(v: Int64): Unit { }
"#,
    );

    for i in 0..24usize {
        let mut body = format!(
            "package {pkg}\n\
             import perfpar.lib.{{Base, Runner, W, Point, Choice, makeW, makePair, touch}}\n\
             \n\
             public class Holder{i} {{\n\
             \x20   public var c{i}: W\n\
             \x20   public init(c: W) {{ this.c{i} = c }}\n\
             \x20   public func run{i}(): Int64 {{\n\
             \x20       let w = c{i}\n\
             \x20       w.foo()\n\
             \x20   }}\n\
             }}\n\
             \n\
             public class Child{i} <: W {{\n\
             \x20   public override func foo(): Int64 {{ super.foo() + 1 }}\n\
             }}\n\
             \n\
             public func localMake{i}(): W {{ makeW() }}\n\
             \n\
             func helper{i}(p: W): Int64 {{ p.foo() }}\n\
             \n\
             public func work{i}(param: W, opt: Option<W>, pair: (W, Int64), any: Any): Int64 {{\n",
            pkg = if i % 2 == 0 {
                format!("perfpar.w{}", i % 3)
            } else {
                format!("perfpar.other{}", i % 3)
            },
        );
        body.push_str("    let a0 = makeW()\n");
        body.push_str(&format!("    let b0 = localMake{i}()\n"));
        body.push_str("    var v0 = W()\n");
        // 大量前置声明 + 交错调用，专门压测前置兄弟声明与 var 改写扫描。
        for j in 1..40usize {
            body.push_str(&format!("    let a{j} = makeW()\n"));
            body.push_str(&format!("    let p{j} = a{}.foo()\n", j - 1));
            if j % 5 == 0 {
                body.push_str(&format!("    let shadow{j} = {{ a{j} => a{j}.foo() }}\n"));
            }
        }
        body.push_str(&format!(
            "    let l = localMake{i}()\n\
             \x20   let pairL = makePair()\n\
             \x20   func nested{i}(q: W): Int64 {{ q.foo() }}\n\
             \x20   nested{i}(param)\n"
        ));
        body.push_str(
            r#"    v0 = param
    touch(inout v0)
    let captured = { => a1.foo() }
    let shadowed = { a1 => a1.foo() }
    let (first, second) = pair
    let (tw, _) = (makeW(), 3)
    if (true) { let inner = makeW(); inner.foo() }
    while (let Some(optW) <- opt) { optW.foo() }
    for (item in [makeW(), W()]) { item.foo() }
    match (any) { case m: W => m.foo(); case _ => () }
    try { touch(inout v0) } catch (e: Exception) { a0.foo() }
"#,
        );
        for j in 0..25usize {
            body.push_str(&format!(
                "    a{j}.foo()\n    b0.foo()\n    v0.foo()\n    param.foo()\n    helper{i}(a{j})\n    makeW().foo()\n"
            ));
        }
        body.push_str("    a0.foo()\n}\n");
        write_file(&root, &worker_rel(i), &body);
    }

    write_file(
        &root,
        "src/main.cj",
        "package perfpar\nimport perfpar.lib.{W, makeW}\n\nmain(): Int64 {\n    let w = makeW()\n    w.foo()\n}\n",
    );
    root
}

fn run_inspect(
    root: &Path,
    store: Option<&mut dyn FileStore>,
    limits: &AnalysisLimits,
) -> (gitnexus_cangjie::graph::CangjieGraphOutput, ReuseStats) {
    let mut stats = ReuseStats::default();
    let graph = inspect_cached_limits(root, |_, _| {}, store, &mut stats, limits).unwrap();
    (graph, stats)
}

fn json_of(graph: &gitnexus_cangjie::graph::CangjieGraphOutput) -> String {
    serde_json::to_string(graph).unwrap()
}

fn reasons_of(graph: &gitnexus_cangjie::graph::CangjieGraphOutput) -> Vec<String> {
    graph
        .analysis
        .failed_files
        .iter()
        .map(|f| format!("{} [{}] {}", f.file, f.stage, f.reason))
        .collect()
}

#[test]
fn parallel_with_store_is_byte_identical_to_serial_and_deterministic() {
    let root = build_rich_project("cold-warm");

    // 1) 无缓存：串行（=1）与多种并行度（含跨 chunk 边界）字节级一致。
    let (serial_graph, _) = run_inspect(&root, None, &limits_with_parallel(1));
    assert!(
        serial_graph.analysis.complete,
        "rich fixture must analyze cleanly: {:?}",
        reasons_of(&serial_graph)
    );
    let serial_json = json_of(&serial_graph);

    for parallel in [2usize, 3, 4, 8, 16, 17] {
        let (par_graph, stats) = run_inspect(&root, None, &limits_with_parallel(parallel));
        assert!(par_graph.analysis.complete, "{:?}", reasons_of(&par_graph));
        assert_eq!(
            json_of(&par_graph),
            serial_json,
            "store=None parallel={parallel} must equal serial"
        );
        assert!(stats.parallel_parses_used >= 1);
    }

    // 2) 带 FileStore 冷启动：串行与并行输出、store.save 顺序完全一致。
    let mut serial_store = MemoryFileStore::default();
    let (serial_store_graph, _) =
        run_inspect(&root, Some(&mut serial_store), &limits_with_parallel(1));
    assert_eq!(json_of(&serial_store_graph), serial_json);

    for parallel in [2usize, 4, 7, 16] {
        let mut par_store = MemoryFileStore::default();
        let (par_store_graph, cold_stats) =
            run_inspect(&root, Some(&mut par_store), &limits_with_parallel(parallel));
        assert_eq!(
            json_of(&par_store_graph),
            serial_json,
            "store cold parallel={parallel} must equal serial"
        );
        assert_eq!(
            par_store.save_order, serial_store.save_order,
            "store.save must be invoked in exact deterministic order"
        );
        assert_eq!(cold_stats.reused_references, 0);

        // 3) 热缓存（证据直接复用）：输出依然字节级一致。
        let (warm_graph, warm_stats) =
            run_inspect(&root, Some(&mut par_store), &limits_with_parallel(parallel));
        assert_eq!(json_of(&warm_graph), serial_json);
        assert!(
            warm_stats.reused_references >= 20,
            "expected cached evidence reuse: {warm_stats:?}"
        );
    }

    // 4) 重复运行并行模式：多次输出字节完全一致。
    for _ in 0..5 {
        let (repeat_graph, _) = run_inspect(&root, None, &limits_with_parallel(9));
        assert_eq!(
            json_of(&repeat_graph),
            serial_json,
            "repeated runs must be deterministic"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn partial_cache_hits_and_rebinding_match_serial() {
    let root = build_rich_project("partial-rebind");

    let mut store = MemoryFileStore::default();
    let _ = run_inspect(&root, Some(&mut store), &limits_with_parallel(1));
    let mut snapshot = store.entries.clone();

    // 将一半条目的 evidence 清空（模拟导入上下文变化后仅符号/imports 仍可复用），
    // 另一半保留完整 evidence；同时修改磁盘上 2 个文件使其 store.load 未命中。
    // 单次运行即可同时覆盖：证据复用、tree=None 的重解析（rebound）、缓存未命中全新解析。
    for (idx, (_key, raw)) in snapshot.iter_mut().enumerate() {
        if idx % 2 == 0 {
            let mut value: serde_json::Value = serde_json::from_str(raw).unwrap();
            value["evidence"] = serde_json::Value::Null;
            *raw = serde_json::to_string(&value).unwrap();
        }
    }
    for i in [0usize, 5] {
        let rel = worker_rel(i);
        let path = root.join(&rel);
        let mut src = std::fs::read_to_string(&path).unwrap();
        src.push_str(&format!("\npublic func added{i}(): Int64 {{ {i} }}\n"));
        std::fs::write(&path, src).unwrap();
    }

    let (serial_graph, _) = run_inspect(&root, None, &limits_with_parallel(1));
    let serial_json = json_of(&serial_graph);
    assert!(
        serial_graph.analysis.complete,
        "fixture must be clean: {:?}",
        reasons_of(&serial_graph)
    );

    for parallel in [1usize, 2, 3, 8] {
        let mut s = MemoryFileStore {
            entries: snapshot.clone(),
            ..Default::default()
        };
        let (graph, stats) = run_inspect(&root, Some(&mut s), &limits_with_parallel(parallel));
        assert!(graph.analysis.complete, "{:?}", reasons_of(&graph));
        assert_eq!(
            json_of(&graph),
            serial_json,
            "mixed cache hit/rebind/miss parallel={parallel} must equal serial"
        );
        assert!(stats.reused_files >= 20, "expected store hits: {stats:?}");
        assert!(stats.rebound_files > 0, "expected rebinds: {stats:?}");
        assert!(
            stats.reused_references > 0,
            "expected reused evidence: {stats:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failure_and_budget_admission_paths_are_identical_under_parallelism() {
    let root = build_rich_project("failures");
    write_file(
        &root,
        "src/broken.cj",
        "package perfpar\nfunc broken( { class Sender { func push(v: Int64): Unit {} }\n",
    );
    // 构造大文件以触发 max_file_bytes 准入拒绝。
    let mut big = String::from("package perfpar\n");
    for i in 0..200 {
        big.push_str(&format!("public func big_fn_{i}(): Int64 {{ {i} }}\n"));
    }
    write_file(&root, "src/big.cj", &big);

    let tight_limits = |parallel| AnalysisLimits {
        max_file_bytes: 2048,
        max_total_bytes: 32 * 1024,
        max_parallel_parses: parallel,
        max_memory_bytes: 28 * 1024,
    };

    let (serial_graph, _) = run_inspect(&root, None, &tight_limits(1));
    assert!(
        !serial_graph.analysis.complete,
        "budget/broken fixture must be incomplete"
    );
    let serial_json = json_of(&serial_graph);

    for parallel in [2usize, 4, 9] {
        let (par_graph, _) = run_inspect(&root, None, &tight_limits(parallel));
        assert!(!par_graph.analysis.complete);
        assert_eq!(
            json_of(&par_graph),
            serial_json,
            "failure/budget serial vs parallel mismatch at {parallel}"
        );

        let mut store = MemoryFileStore::default();
        let (store_par_graph, _) = run_inspect(&root, Some(&mut store), &tight_limits(parallel));
        assert_eq!(
            json_of(&store_par_graph),
            serial_json,
            "failure/budget with store mismatch at {parallel}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// 返回按 project.source_files 实际发现顺序排列的两个相对路径，保证前者在后者之前。
/// 因 read_dir 顺序与文件名字典序无关，写入原始字节前先通过项目模型确认顺序。
fn ordered_pair(root: &Path, rel_a: &str, rel_b: &str) -> (String, String) {
    write_file(root, rel_a, "package p\n");
    write_file(root, rel_b, "package p\n");
    let project = gitnexus_cangjie::project::build_project_model(root).unwrap();
    let pos_of = |rel: &str| {
        project
            .source_files
            .iter()
            .position(|p| gitnexus_cangjie::project::relative_path(root, p) == rel)
            .unwrap()
    };
    if pos_of(rel_a) < pos_of(rel_b) {
        (rel_a.to_string(), rel_b.to_string())
    } else {
        (rel_b.to_string(), rel_a.to_string())
    }
}

fn exact_32_byte_cj_source() -> String {
    let mut s = String::from("package p\nfunc f(): Int64 { 1 }\n");
    while s.len() < 32 {
        s.push(' ');
    }
    assert_eq!(s.len(), 32);
    s
}

fn assert_stats_accounting_matches_serial(serial: &ReuseStats, par: &ReuseStats) {
    assert_eq!(par.source_reads, serial.source_reads, "source_reads");
    assert_eq!(par.source_bytes, serial.source_bytes, "source_bytes");
    assert_eq!(par.parsed_files, serial.parsed_files, "parsed_files");
    assert_eq!(par.reused_files, serial.reused_files, "reused_files");
    assert_eq!(
        par.reused_references, serial.reused_references,
        "reused_references"
    );
    assert_eq!(par.rebound_files, serial.rebound_files, "rebound_files");
    assert_eq!(
        par.peak_in_memory_source_bytes, serial.peak_in_memory_source_bytes,
        "peak_in_memory_source_bytes"
    );
}

fn check_failed_read_budget_case(tag: &str, total_limit: u64, memory_limit: u64) {
    let root = temp_root(tag);
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname = \"p\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
    );
    let (bad_rel, good_rel) = ordered_pair(&root, "src/a_slot.cj", "src/b_slot.cj");
    // 坏文件 8 个非 UTF-8 字节：自身能进入预算准入，但 read_to_string 失败、不贡献 read_bytes/memory_bytes。
    std::fs::write(
        root.join(&bad_rel),
        [0xFFu8, 0xFE, 0xFD, 0xFC, 0xFB, 0xFA, 0xF9, 0xF8],
    )
    .unwrap();
    let good_src = exact_32_byte_cj_source();
    std::fs::write(root.join(&good_rel), &good_src).unwrap();

    // 确认坏文件确实在 project.source_files 中排在好文件之前。
    let project = gitnexus_cangjie::project::build_project_model(&root).unwrap();
    let bad_pos = project
        .source_files
        .iter()
        .position(|p| gitnexus_cangjie::project::relative_path(&root, p) == bad_rel)
        .unwrap();
    let good_pos = project
        .source_files
        .iter()
        .position(|p| gitnexus_cangjie::project::relative_path(&root, p) == good_rel)
        .unwrap();
    assert!(bad_pos < good_pos);

    let limits = |par: usize| AnalysisLimits {
        max_file_bytes: 4096,
        max_total_bytes: total_limit,
        max_parallel_parses: par,
        max_memory_bytes: memory_limit,
    };

    // 串行基线（带 FileStore 与不带 FileStore）。
    let mut serial_store = MemoryFileStore::default();
    let (serial_store_graph, serial_store_stats) =
        run_inspect(&root, Some(&mut serial_store), &limits(1));
    let (serial_plain_graph, serial_plain_stats) = run_inspect(&root, None, &limits(1));
    assert_eq!(json_of(&serial_store_graph), json_of(&serial_plain_graph));

    // 坏文件 read 失败，好文件必须被分析。
    assert_eq!(
        serial_store_graph.analysis.analyzed_files,
        vec![good_rel.clone()],
        "serial baseline must analyze only the valid 32-byte file"
    );
    assert_eq!(serial_store_graph.analysis.failed_files.len(), 1);
    assert_eq!(serial_store_graph.analysis.failed_files[0].stage, "read");
    assert_eq!(serial_store_graph.analysis.failed_files[0].file, bad_rel);
    assert_eq!(serial_store_stats.parsed_files, 1);
    assert_eq!(serial_store_stats.source_reads, 2);

    // 并行 par=2 带 FileStore：必须与串行完全一致，绝不能跳过第二个文件。
    let mut par_store = MemoryFileStore::default();
    let (par_store_graph, par_store_stats) = run_inspect(&root, Some(&mut par_store), &limits(2));
    assert_eq!(
        json_of(&par_store_graph),
        json_of(&serial_store_graph),
        "{tag}: par=2 with FileStore must equal serial"
    );
    assert_eq!(
        par_store_graph.analysis.analyzed_files,
        vec![good_rel.clone()],
        "{tag}: second file must be analyzed under par=2"
    );
    assert_stats_accounting_matches_serial(&serial_store_stats, &par_store_stats);

    // 无 FileStore 并行同样一致。
    let (par_plain_graph, par_plain_stats) = run_inspect(&root, None, &limits(2));
    assert_eq!(json_of(&par_plain_graph), json_of(&serial_plain_graph));
    assert_stats_accounting_matches_serial(&serial_plain_stats, &par_plain_stats);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_utf8_read_does_not_steal_max_total_bytes_from_later_file() {
    check_failed_read_budget_case("bad-utf8-total-bytes", 32, 4096);
}

#[test]
fn failed_utf8_read_does_not_steal_max_memory_bytes_from_later_file() {
    check_failed_read_budget_case("bad-utf8-memory-bytes", 4096, 32);
}

#[test]
fn interleaved_failed_reads_and_budget_limits_match_serial() {
    let root = temp_root("interleaved-bad-budget");
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname = \"p\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
    );
    // 6 个文件按 source_files 实际顺序交错写入坏 UTF-8（不同长度）与合法源码（不同长度）。
    let mut rels: Vec<String> = (0..6).map(|i| format!("src/f{i}.cj")).collect();
    write_file(&root, &rels[0], "package p\n");
    write_file(&root, &rels[1], "package p\n");
    write_file(&root, &rels[2], "package p\n");
    write_file(&root, &rels[3], "package p\n");
    write_file(&root, &rels[4], "package p\n");
    write_file(&root, &rels[5], "package p\n");
    let project = gitnexus_cangjie::project::build_project_model(&root).unwrap();
    let rel_of =
        |i: usize| gitnexus_cangjie::project::relative_path(&root, &project.source_files[i]);
    rels = (0..6).map(rel_of).collect();
    assert_eq!(rels.len(), 6);

    let bad_lens = [10usize, 0, 14, 0, 8, 0];
    let good_lens = [0usize, 25, 0, 20, 0, 12];
    for (i, rel) in rels.iter().enumerate() {
        if bad_lens[i] > 0 {
            std::fs::write(root.join(rel), vec![0xFFu8; bad_lens[i]]).unwrap();
        } else {
            // 恰好 good_lens[i] 字节的合法包声明 + 空白（>= 12 字节），长度精确可控。
            let mut body = String::from("package p\n");
            body.push_str(&" ".repeat(good_lens[i] - 11));
            body.push('\n');
            assert_eq!(body.len(), good_lens[i]);
            std::fs::write(root.join(rel), body).unwrap();
        }
    }

    for (total_cap, mem_cap) in [(32u64, 4096u64), (32, 32), (45, 4096), (4096, 45), (50, 36)] {
        let limits = |par: usize| AnalysisLimits {
            max_file_bytes: 4096,
            max_total_bytes: total_cap,
            max_parallel_parses: par,
            max_memory_bytes: mem_cap,
        };
        let mut serial_store = MemoryFileStore::default();
        let (serial_graph, serial_stats) = run_inspect(&root, Some(&mut serial_store), &limits(1));
        let serial_json = json_of(&serial_graph);
        for par in [2usize, 3, 4] {
            let mut par_store = MemoryFileStore::default();
            let (par_graph, par_stats) = run_inspect(&root, Some(&mut par_store), &limits(par));
            assert_eq!(
                json_of(&par_graph),
                serial_json,
                "interleaved total={total_cap} mem={mem_cap} par={par} store graph mismatch"
            );
            assert_stats_accounting_matches_serial(&serial_stats, &par_stats);
            assert_eq!(
                par_store.save_order, serial_store.save_order,
                "interleaved store.save order must match serial"
            );

            let (par_plain_graph, par_plain_stats) = run_inspect(&root, None, &limits(par));
            assert_eq!(json_of(&par_plain_graph), serial_json);
            assert_stats_accounting_matches_serial(&serial_stats, &par_plain_stats);
        }
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn warm_cache_reuse_reports_zero_parsed_files_and_zero_parallel_parses_used() {
    let root = build_rich_project("warm-parallel-stats");
    let mut store = MemoryFileStore::default();

    // 冷启动填充缓存。
    let (cold_graph, cold_stats) = run_inspect(&root, Some(&mut store), &limits_with_parallel(4));
    assert!(
        cold_graph.analysis.complete,
        "{:?}",
        reasons_of(&cold_graph)
    );
    assert!(cold_stats.parsed_files > 0);
    assert!(cold_stats.parallel_parses_used > 0);

    // 热缓存：全部证据直接复用，parsed_files 与 parallel_parses_used 必须为 0。
    let (warm_graph, warm_stats) = run_inspect(&root, Some(&mut store), &limits_with_parallel(4));
    assert_eq!(json_of(&warm_graph), json_of(&cold_graph));
    assert_eq!(warm_stats.parsed_files, 0, "warm stats: {warm_stats:?}");
    assert_eq!(
        warm_stats.parallel_parses_used, 0,
        "warm run must report zero parallel_parses_used: {warm_stats:?}"
    );
    assert_eq!(warm_stats.rebound_files, 0);
    assert!(warm_stats.reused_files >= 20, "{warm_stats:?}");
    assert!(warm_stats.reused_references >= 20, "{warm_stats:?}");

    // 全部缓存命中但缺少 evidence（触发重绑定 reparse/extract）时，parallel_parses_used 必须非零。
    let mut partial = store.entries.clone();
    for (_key, raw) in partial.iter_mut() {
        let mut value: serde_json::Value = serde_json::from_str(raw).unwrap();
        value["evidence"] = serde_json::Value::Null;
        *raw = serde_json::to_string(&value).unwrap();
    }
    let mut partial_store = MemoryFileStore {
        entries: partial,
        ..Default::default()
    };
    let (rebind_graph, rebind_stats) =
        run_inspect(&root, Some(&mut partial_store), &limits_with_parallel(4));
    assert_eq!(json_of(&rebind_graph), json_of(&cold_graph));
    assert_eq!(rebind_stats.rebound_files, warm_stats.reused_files);
    assert!(
        rebind_stats.parallel_parses_used > 0 && rebind_stats.parallel_parses_used <= 4,
        "rebind jobs must count toward parallel_parses_used: {rebind_stats:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn default_parallelism_matches_expected_default_and_serial_output() {
    if std::env::var_os("CODELATTICE_CJ_MAX_PARALLEL_PARSES").is_none() {
        let expected = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        assert_eq!(AnalysisLimits::default().max_parallel_parses, expected);
    }
    let default_parallel = AnalysisLimits::default().max_parallel_parses;
    assert!((1..=16).contains(&default_parallel));

    let root = build_rich_project("default-limits");
    let (serial_graph, _) = run_inspect(&root, None, &limits_with_parallel(1));
    let (default_graph, default_stats) = run_inspect(&root, None, &AnalysisLimits::default());
    assert!(default_graph.analysis.complete);
    assert_eq!(
        json_of(&default_graph),
        json_of(&serial_graph),
        "AnalysisLimits::default() must equal serial output"
    );
    assert_eq!(default_stats.max_parallel_parses, default_parallel);
    assert!(default_stats.parallel_parses_used <= default_parallel);
    assert!(default_stats.parallel_parses_used >= 1);

    let _ = std::fs::remove_dir_all(&root);
}

/// 这里只验证合并后的缓存访问顺序。实际读取次数（含丢弃结果）由
/// pipeline::tests::budget_read_attempts_per_path 在读取点验证。
#[derive(Default)]
struct ReadTrackingStore {
    inner: MemoryFileStore,
    load_calls: Vec<PathBuf>,
}

impl FileStore for ReadTrackingStore {
    fn begin(&mut self, project: &CangjieProject) {
        self.load_calls.clear();
        self.inner.begin(project);
    }

    fn load(&mut self, path: &Path, source: &str) -> Option<FileFacts> {
        self.load_calls.push(path.to_path_buf());
        self.inner.load(path, source)
    }

    fn admits(&self, path: &Path) -> bool {
        self.inner.admits(path)
    }

    fn save(&mut self, path: &Path, unit: &FileFacts) {
        self.inner.save(path, unit);
    }
}

/// review_a2 MUST_FIX #1 场景 (a)：par=2，limit=33，[1B 非法 UTF-8, 32B 合法源码]。
/// 两个文件都应在各自预算内被准入并各读一次：坏文件 read 失败不贡献字节，
/// 好文件的结果应保留，合并后的计数和缓存访问应与串行一致。
#[test]
fn budget_33_pending_read_boundary_reads_each_file_at_most_once() {
    for (total_limit, memory_limit, tag) in [
        (33u64, 4096u64, "a-total33"),
        (4096u64, 33u64, "a-mem33"),
        (33u64, 33u64, "a-both33"),
    ] {
        let root = temp_root(tag);
        write_file(
            &root,
            "cjpm.toml",
            "[package]\nname = \"p\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
        );
        // 先占位建立目录项，按 project.source_files 实际顺序写入坏/好内容，消除 read_dir 顺序假设。
        write_file(&root, "src/slot0.cj", "package p\n");
        write_file(&root, "src/slot1.cj", "package p\n");
        let project = gitnexus_cangjie::project::build_project_model(&root).unwrap();
        assert_eq!(project.source_files.len(), 2);
        let bad_abs = project.source_files[0].clone();
        let good_abs = project.source_files[1].clone();
        let bad_rel = gitnexus_cangjie::project::relative_path(&root, &bad_abs);
        let good_rel = gitnexus_cangjie::project::relative_path(&root, &good_abs);

        std::fs::write(&bad_abs, [0xFFu8]).unwrap(); // 恰好 1 字节非法 UTF-8
        let good_src = exact_32_byte_cj_source();
        assert_eq!(good_src.len(), 32);
        std::fs::write(&good_abs, &good_src).unwrap();

        let limits = |par: usize| AnalysisLimits {
            max_file_bytes: 4096,
            max_total_bytes: total_limit,
            max_parallel_parses: par,
            max_memory_bytes: memory_limit,
        };

        let mut serial_store = ReadTrackingStore::default();
        let (serial_graph, serial_stats) = run_inspect(&root, Some(&mut serial_store), &limits(1));
        assert_eq!(serial_stats.source_reads, 2);
        assert_eq!(serial_graph.analysis.analyzed_files, vec![good_rel.clone()]);
        assert_eq!(serial_store.load_calls, vec![good_abs.clone()]);

        let mut par_store = ReadTrackingStore::default();
        let (par_graph, par_stats) = run_inspect(&root, Some(&mut par_store), &limits(2));
        assert_eq!(
            par_stats.source_reads, 2,
            "{tag}: unexpected source_reads: {par_stats:?}"
        );
        assert_eq!(
            par_store.load_calls,
            vec![good_abs.clone()],
            "{tag}: 32B file must reach store.load exactly once; bad UTF-8 never reaches load"
        );
        assert_eq!(par_graph.analysis.analyzed_files, vec![good_rel.clone()]);
        assert_eq!(par_graph.analysis.failed_files.len(), 1);
        assert_eq!(par_graph.analysis.failed_files[0].file, bad_rel);
        assert_eq!(par_graph.analysis.failed_files[0].stage, "read");
        assert_eq!(par_stats.parsed_files, 1);
        assert_eq!(par_stats.source_bytes, 32);
        assert_eq!(json_of(&par_graph), json_of(&serial_graph));
        assert_stats_accounting_matches_serial(&serial_stats, &par_stats);

        // 无 FileStore 的 par=2 同样入账 2 次且输出一致。
        let (par_plain_graph, par_plain_stats) = run_inspect(&root, None, &limits(2));
        assert_eq!(par_plain_stats.source_reads, 2);
        assert_eq!(par_plain_stats.source_bytes, 32);
        assert_eq!(json_of(&par_plain_graph), json_of(&serial_graph));

        let _ = std::fs::remove_dir_all(&root);
    }
}

/// review_a2 MUST_FIX #1 场景 (b)：par=3，limit=32，[1B 非法 UTF-8, 32B 合法, 12B 合法]。
/// 文件 0 准入后 reserved=1，文件 1 触发 `1+32 > 32` 且 reserved>0 立即截断首批；
/// 文件 0 read 失败后真实水位归 0，文件 1 在第二批准入并读取成功（read_bytes=32）；
/// 文件 2 随后面对 `32+12 > 32` 且 reserved==0 直接报预算跳过，绝不进入并行读取批次。
#[test]
fn budget_32_skipped_tail_file_is_never_read_before_skip() {
    for (total_limit, memory_limit, expected_stage, tag) in [
        (32u64, 4096u64, "total-size-limit", "b-total32"),
        (4096u64, 32u64, "memory-limit", "b-mem32"),
        (32u64, 32u64, "total-size-limit", "b-both32"),
    ] {
        let root = temp_root(tag);
        write_file(
            &root,
            "cjpm.toml",
            "[package]\nname = \"p\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
        );
        write_file(&root, "src/slot0.cj", "package p\n");
        write_file(&root, "src/slot1.cj", "package p\n");
        write_file(&root, "src/slot2.cj", "package p\n");
        let project = gitnexus_cangjie::project::build_project_model(&root).unwrap();
        assert_eq!(project.source_files.len(), 3);
        let bad_abs = project.source_files[0].clone();
        let good_abs = project.source_files[1].clone();
        let tail_abs = project.source_files[2].clone();
        let bad_rel = gitnexus_cangjie::project::relative_path(&root, &bad_abs);
        let good_rel = gitnexus_cangjie::project::relative_path(&root, &good_abs);
        let tail_rel = gitnexus_cangjie::project::relative_path(&root, &tail_abs);

        std::fs::write(&bad_abs, [0xFFu8]).unwrap(); // 1 字节非法 UTF-8
        std::fs::write(&good_abs, exact_32_byte_cj_source()).unwrap(); // 32 字节合法
        std::fs::write(&tail_abs, "package p\n \n").unwrap(); // 恰好 12 字节合法包声明
        assert_eq!(std::fs::metadata(&tail_abs).unwrap().len(), 12);

        let limits = |par: usize| AnalysisLimits {
            max_file_bytes: 4096,
            max_total_bytes: total_limit,
            max_parallel_parses: par,
            max_memory_bytes: memory_limit,
        };

        let mut serial_store = ReadTrackingStore::default();
        let (serial_graph, serial_stats) = run_inspect(&root, Some(&mut serial_store), &limits(1));
        let (serial_plain_graph, serial_plain_stats) = run_inspect(&root, None, &limits(1));
        assert_eq!(serial_stats.source_reads, 2);
        assert_eq!(serial_plain_stats.source_reads, 2);

        let mut par_store = ReadTrackingStore::default();
        let (par_graph, par_stats) = run_inspect(&root, Some(&mut par_store), &limits(3));
        assert_eq!(
            par_stats.source_reads, 2,
            "{tag}: expected source_reads=2, got {}",
            par_stats.source_reads
        );
        assert_eq!(
            par_store.load_calls,
            vec![good_abs.clone()],
            "{tag}: only the 32B file should reach store.load"
        );
        assert_eq!(par_graph.analysis.discovered_files.len(), 3);
        assert_eq!(par_graph.analysis.analyzed_files, vec![good_rel.clone()]);
        assert_eq!(par_graph.analysis.failed_files.len(), 2);
        assert_eq!(par_graph.analysis.failed_files[0].file, bad_rel);
        assert_eq!(par_graph.analysis.failed_files[0].stage, "read");
        assert_eq!(par_graph.analysis.failed_files[1].file, tail_rel);
        assert_eq!(par_graph.analysis.failed_files[1].stage, expected_stage);
        assert!(
            par_graph.analysis.failed_files[1]
                .reason
                .contains("skipped before read")
                && par_graph.analysis.failed_files[1]
                    .reason
                    .contains("already 32, this file 12"),
            "{tag}: unexpected budget-skip reason: {}",
            par_graph.analysis.failed_files[1].reason
        );
        assert_eq!(par_stats.parsed_files, 1);
        assert_eq!(par_stats.source_bytes, 32);
        assert_eq!(par_stats.peak_in_memory_source_bytes, 32);
        assert_eq!(json_of(&par_graph), json_of(&serial_graph));
        assert_stats_accounting_matches_serial(&serial_stats, &par_stats);

        let (par_plain_graph, par_plain_stats) = run_inspect(&root, None, &limits(3));
        assert_eq!(par_plain_stats.source_reads, 2, "{tag}: plain source_reads");
        assert_eq!(json_of(&par_plain_graph), json_of(&serial_plain_graph));
        assert_stats_accounting_matches_serial(&serial_plain_stats, &par_plain_stats);

        let _ = std::fs::remove_dir_all(&root);
    }
}

fn single_file_project(tag: &str, bytes: &[u8]) -> PathBuf {
    let root = temp_root(tag);
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname = \"p\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
    );
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/only.cj"), bytes).unwrap();
    let project = gitnexus_cangjie::project::build_project_model(&root).unwrap();
    assert_eq!(
        project.source_files.len(),
        1,
        "fixture must contain exactly one discovered source file"
    );
    root
}

/// review_a2 MUST_FIX #2：单个语法错误文件进入 parse() 失败，
/// 无论 max_parallel_parses=1 还是默认并发配置，parsed_files=1 且 parallel_parses_used=1。
#[test]
fn single_malformed_file_reports_one_parsed_and_one_parallel_job() {
    let root = single_file_project(
        "single-malformed",
        b"package p\nfunc broken( { class Sender { func push(v: Int64): Unit {} }\n",
    );
    for limits in [limits_with_parallel(1), AnalysisLimits::default()] {
        let (plain_graph, plain_stats) = run_inspect(&root, None, &limits);
        assert!(!plain_graph.analysis.complete);
        assert_eq!(plain_graph.analysis.failed_files.len(), 1);
        assert_eq!(plain_graph.analysis.failed_files[0].stage, "parse");
        assert_eq!(plain_stats.source_reads, 1);
        assert_eq!(plain_stats.parsed_files, 1, "plain: {plain_stats:?}");
        assert_eq!(
            plain_stats.parallel_parses_used, 1,
            "plain failed parse must count 1 job: {plain_stats:?}"
        );

        let mut store = MemoryFileStore::default();
        let (store_graph, store_stats) = run_inspect(&root, Some(&mut store), &limits);
        assert_eq!(json_of(&store_graph), json_of(&plain_graph));
        assert_eq!(store_stats.parsed_files, 1, "store: {store_stats:?}");
        assert_eq!(
            store_stats.parallel_parses_used, 1,
            "store: {store_stats:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// review_a2 MUST_FIX #2：完整热缓存复用不触发任何 parse()/引用提取任务，
/// parsed_files=0 且 parallel_parses_used=0。
#[test]
fn full_warm_cache_reuse_reports_zero_parsed_and_parallel_jobs() {
    let root = single_file_project(
        "single-warm",
        b"package p\npublic func helper(): Int64 { 1 }\npublic func run(): Int64 { helper() }\n",
    );
    let mut store = MemoryFileStore::default();
    let (cold_graph, cold_stats) = run_inspect(&root, Some(&mut store), &limits_with_parallel(1));
    assert!(cold_graph.analysis.complete);
    assert_eq!(store.entries.len(), 1, "cold run must populate cache");
    assert_eq!(cold_stats.parsed_files, 1);
    assert_eq!(cold_stats.parallel_parses_used, 1);

    for limits in [
        limits_with_parallel(1),
        limits_with_parallel(4),
        AnalysisLimits::default(),
    ] {
        let (warm_graph, warm_stats) = run_inspect(&root, Some(&mut store), &limits);
        assert_eq!(json_of(&warm_graph), json_of(&cold_graph));
        assert_eq!(warm_stats.parsed_files, 0, "warm: {warm_stats:?}");
        assert_eq!(warm_stats.parallel_parses_used, 0, "warm: {warm_stats:?}");
        assert_eq!(warm_stats.reused_files, 1);
        assert_eq!(warm_stats.reused_references, 1);
        assert_eq!(warm_stats.rebound_files, 0);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// review_a2 MUST_FIX #2：读取阶段即失败的文件从未到达 parse()，
/// parsed_files=0 且 parallel_parses_used=0（invalid UTF-8 走 read_to_string 失败路径）。
#[test]
fn single_read_failure_reports_zero_parsed_and_parallel_jobs() {
    let root = single_file_project("single-bad-utf8", &[0xFFu8, 0xFE, 0xFD]);
    for limits in [
        limits_with_parallel(1),
        limits_with_parallel(4),
        AnalysisLimits::default(),
    ] {
        let (plain_graph, plain_stats) = run_inspect(&root, None, &limits);
        assert!(!plain_graph.analysis.complete);
        assert_eq!(plain_graph.analysis.failed_files.len(), 1);
        assert_eq!(plain_graph.analysis.failed_files[0].stage, "read");
        assert_eq!(plain_stats.source_reads, 1);
        assert_eq!(plain_stats.source_bytes, 0);
        assert_eq!(plain_stats.parsed_files, 0, "plain: {plain_stats:?}");
        assert_eq!(
            plain_stats.parallel_parses_used, 0,
            "plain: {plain_stats:?}"
        );

        let mut store = MemoryFileStore::default();
        let (_store_graph, store_stats) = run_inspect(&root, Some(&mut store), &limits);
        assert_eq!(store_stats.source_reads, 1);
        assert_eq!(store_stats.parsed_files, 0, "store: {store_stats:?}");
        assert_eq!(
            store_stats.parallel_parses_used, 0,
            "store: {store_stats:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
