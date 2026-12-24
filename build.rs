// Rust guideline compliant 2026-02-16

//! Embeds the Windows executable icon and version metadata, and corrects one
//! import a dependency gets wrong.
//!
//! Without the metadata the binaries ship with the default blank icon, which is what
//! Explorer, the taskbar and the tray all fall back to.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=IRACEPLAN");

    // Only Windows builds carry a resource section; on any other target this
    // is a no-op rather than a build failure.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    link_thread_waits_correctly();
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("FileDescription", "iRacing overlay and session launcher");
    res.set("ProductName", "race-tools");
    if let Err(err) = res.compile() {
        // A missing resource compiler shouldn't stop anyone building the
        // tools; they just get the default icon.
        println!("cargo:warning=could not embed the executable icon: {err}");
    }
}

/// Binds the standard library's thread waits to the DLL that implements them.
///
/// `iracing-telem` pulls in `windows` 0.32, whose import library claims
/// `WaitOnAddress` and its two wakes live in `vertdll.dll`, which is for code
/// inside a security enclave. With Rust 1.100, debug and test builds took two
/// of the three from there, and the first thread to wait crashed inside
/// `ntdll`: every `cargo test` died on its first test. The release build
/// happened to link correctly. Later `windows` releases have it right.
///
/// `/INCLUDE` makes the linker look the names up before it reads any
/// dependency, and `synchronization.lib`, the SDK's own library for them, is
/// the first place it then finds them. Safe to delete once nothing in
/// `Cargo.lock` needs `windows_x86_64_msvc` 0.32.
fn link_thread_waits_correctly() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    println!("cargo:rustc-link-lib=dylib=synchronization");
    for name in ["WaitOnAddress", "WakeByAddressAll", "WakeByAddressSingle"] {
        println!("cargo:rustc-link-arg=/INCLUDE:{name}");
    }
}
