fn main() {
    #[cfg(feature = "tree-sitter-cangjie")]
    {
        // cc 的环境监视不会自动覆盖 vendor 源文件；增量构建必须重新编译
        // 已更新的 parser/scanner/header，避免修复后继续链接旧语法表。
        println!("cargo:rerun-if-changed=vendor/tree-sitter-cangjie/src");
        cc::Build::new()
            .include("vendor/tree-sitter-cangjie/src")
            .file("vendor/tree-sitter-cangjie/src/parser.c")
            .file("vendor/tree-sitter-cangjie/src/scanner.c")
            .compile("tree-sitter-cangjie");
    }
}
