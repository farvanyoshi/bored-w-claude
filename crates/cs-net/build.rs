//! Compresses the Public Suffix List into the program.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/psl.txt");
    let list = std::fs::read("src/psl.txt").expect("read the list");
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    let packed = cs_codec::zlib::compress(&list, 9);
    std::fs::write(std::path::Path::new(&out).join("psl.txt.z"), packed).expect("write");
}
