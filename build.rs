fn main() {
    // Third-party ELF modules request this public ABI by its SONAME. On
    // A5OS the private helper supplies it directly, from its own Rust
    // exports. Nothing named libnautilus-extension is installed or linked.
    println!(
        "cargo:rustc-link-arg-bin=harbor-extension-host=-Wl,-soname,libnautilus-extension.so.4"
    );
    println!(
        "cargo:rustc-link-arg-bin=harbor-extension-host=-Wl,--export-dynamic-symbol=nautilus_*"
    );
}
