use std::io::Write;

fn main() {
    // Douyin's signing script is 600 KB of JavaScript; packed it is about a
    // sixth of that in the executable. sites/douyin.rs unpacks it on first use.
    let src = "src/sites/js/douyin_webmssdk.js";
    println!("cargo:rerun-if-changed={src}");
    let js = std::fs::read(src).expect(src);
    let mut packed = Vec::new();
    {
        let mut z = brotli::CompressorWriter::new(&mut packed, 1 << 16, 11, 22);
        z.write_all(&js).unwrap();
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("douyin_webmssdk.js.br"), packed).unwrap();
}
