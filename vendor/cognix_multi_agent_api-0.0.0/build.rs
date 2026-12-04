use regex::Regex;
use std::io::{Result, Write};

fn main() -> Result<()> {
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // In a full repo checkout the protos live next to the crate at
    // apis/<api>/<version>/. When the crate is consumed through a vendored or
    // packaged source that only contains this crate's directory, fall back to
    // the copies bundled in `protos/`.
    let repo_proto_path = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let bundled_proto_path = manifest_dir.join("protos");
    let has_proto_files = |dir: &std::path::Path| {
        dir.read_dir().is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "proto")
            })
        })
    };
    let proto_path = if has_proto_files(&repo_proto_path) {
        repo_proto_path
    } else {
        bundled_proto_path
    };

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let re_features = Regex::new(r"option features.*").unwrap();
    let re_reserved = Regex::new(r"reserved\s+([a-zA-Z_][a-zA-Z0-9_]*);").unwrap();

    let mut proto_files = Vec::new();
    for proto in proto_path
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path())
    {
        if proto.extension().is_none_or(|ext| ext != "proto") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", proto.display());

        let file_name = proto.file_name().unwrap();
        let out_path = out_dir.join(file_name);
        let mut out_file = std::fs::File::create(&out_path).unwrap();

        let proto_content = std::fs::read_to_string(&proto).expect("Failed to read proto file");

        let modified_content = re_features
            .replace_all(&proto_content, "")
            .replace(r#"edition = "2023";"#, r#"syntax = "proto3";"#)
            .replace(r#"import "google/protobuf/go_features.proto";"#, "");

        // Quote reserved identifiers
        let modified_content = re_reserved.replace_all(&modified_content, "reserved \"$1\";");

        out_file
            .write_all(modified_content.as_bytes())
            .expect("Failed to write to output file");

        proto_files.push(out_path);
    }

    prost_reflect_build::Builder::new()
        .descriptor_pool("crate::DESCRIPTOR_POOL")
        .compile_protos(&proto_files, &[out_dir])?;
    Ok(())
}
