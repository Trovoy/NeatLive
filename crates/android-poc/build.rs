fn main() {
    slint_build::compile("ui/phone.slint").expect("phone.slint");
    // Skia and the other C++ code are compiled against the NDK's libc++, but
    // nothing links it. Link it statically, as libmpv.so does.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-lib=static=c++_static");
        println!("cargo:rustc-link-lib=static=c++abi");
    }
}
