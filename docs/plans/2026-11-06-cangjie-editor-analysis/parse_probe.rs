use std::path::Path;

fn main() {
    for path in std::env::args().skip(1) {
        let source = std::fs::read_to_string(&path).expect("read probe source");
        let tree = gitnexus_cangjie::extractors::parse_cangjie_source(&source)
            .expect("initialize and parse Cangjie source");
        println!("FILE\t{}", Path::new(&path).display());
        let mut pending = vec![tree.root_node()];
        let mut material_count = 0;
        let mut whitespace_count = 0;
        while let Some(node) = pending.pop() {
            let text = node.utf8_text(source.as_bytes()).unwrap_or("");
            let material = node.is_missing()
                || (node.is_error() && text.chars().any(|ch| !ch.is_whitespace()));
            if node.is_error() && !material {
                whitespace_count += 1;
            }
            if material {
                material_count += 1;
                if material_count <= 20 {
                    let position = node.start_position();
                    let preview: String = text.chars().take(160).collect();
                    println!(
                        "ERROR\t{}:{}\tkind={}\tmissing={}\tparent={}\ttext={preview:?}",
                        position.row + 1,
                        position.column + 1,
                        node.kind(),
                        node.is_missing(),
                        node.parent().map(|parent| parent.kind()).unwrap_or("")
                    );
                }
            }
            for index in (0..node.child_count()).rev() {
                if let Some(child) = node.child(index as u32) {
                    pending.push(child);
                }
            }
        }
        println!("TOTAL\tmaterial={material_count}\twhitespace={whitespace_count}");
    }
}
