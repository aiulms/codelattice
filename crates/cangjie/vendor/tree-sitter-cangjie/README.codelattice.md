# CodeLattice vendoring notes

Grammar sources were recovered on 2026-11-06 from the same author's upstream mirror:
[cangjielanguage-sig/tree-sitter-cangjie, 2fac636da4191550463a456396cb2680121acf6b](https://github.com/cangjielanguage-sig/tree-sitter-cangjie/tree/2fac636da4191550463a456396cb2680121acf6b).
The original `README.OpenSource` pointer was unavailable (HTTP 403). The existing
Mulan PSL v2 license and scanner are preserved. Upstream grammar trailing whitespace
is trimmed; no application runtime dependency is added.

The local grammar changes are:

- Keep byte character literals in one `byteLiteral` token in every expression context.
- Accept the grammar's existing contextual identifiers in variable binding/callee positions.
- Accept qualified enum patterns without a payload tuple, preserving bare variable patterns.
- Allow newlines before return types; retain operator declaration ambiguity until the following token.

`grammar.js`, `grammar_common.js`, and `grammar_literal.js` are the maintained
sources. `src/parser.c`, `src/grammar.json`, `src/node-types.json`, and the
`src/tree_sitter` headers are generated together, never patched by hand.

Regenerate from this directory with **tree-sitter CLI 0.22.6, ABI 14**:

```sh
tree-sitter generate --no-bindings --abi 14
```

The official macOS arm64 generator used for this repair reports commit
`b40f342067a89cd6331bf4c27407588320f3c263`; its SHA-256 is
`54ec8b7ffcbb33c8ab24c0f34d234c04fa3288b36c038663613b21fe47508133`.
`package.json` only prevents the generator from creating unrelated default
binding/package metadata with an incorrect license.

From the CodeLattice root, verify with:

```sh
cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie --test cangjie_editor_regressions
```

The fixture's syntax samples were compiled with Cangjie 1.1.3. Malformed declarations
must still fail; method dispatch, macro expansion, and type inference are not added.
