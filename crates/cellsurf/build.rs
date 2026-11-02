fn main() {
    // With the CEF engine, libcef.so and its resources are copied next to
    // the executable; let the dynamic loader find them there.
    if std::env::var_os("CARGO_FEATURE_CEF").is_some() {
        let target = std::env::var("TARGET").unwrap_or_default();
        if target.contains("linux") {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
        }
    }
}
