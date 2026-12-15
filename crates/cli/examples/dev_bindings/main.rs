//! 离线开发查询。只读显式列出的外部接口，不构造跨语言 CALLS。
#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
use gitnexus_rust_core_cli::native_bindings as query;
fn main() {
    #[cfg(all(
        feature = "tree-sitter-cangjie",
        feature = "tree-sitter-c",
        feature = "tree-sitter-cpp",
        feature = "tree-sitter-objc",
        feature = "tree-sitter-arkts"
    ))]
    {
        let args: Vec<_> = std::env::args().collect();
        if args.len() == 3 {
            let answer = query::run(std::path::Path::new(&args[1]), &args[2]).unwrap_or_else(
                |e| serde_json::json!({"status":"unknown","missing":e.to_string()}),
            );
            println!("{answer}");
            return;
        }
    }
    eprintln!("dev_bindings <bindings.json> <name> (build with Cangjie, C, C++, ObjC and ArkTS)");
    std::process::exit(2)
}
