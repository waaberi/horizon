// winit's existing Web backend needs wasm-bindgen's event loop in the DOM.
// Here the WASI game runs in a dedicated worker. Keep the upstream public API,
// event types, and key translation tables and supply only the platform backend.
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=WINIT_SOURCE");
    let root = env::var_os("WINIT_SOURCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let cargo = env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap()).join(".cargo"));
            let version = env!("CARGO_PKG_VERSION");
            fs::read_dir(cargo.join("registry/src"))
                .unwrap()
                .flatten()
                .map(|entry| entry.path().join(format!("winit-{version}")))
                .find(|path| path.join("src/lib.rs").exists())
                .expect("fetch winit for the desktop build first, or set WINIT_SOURCE")
        });
    let src = root.join("src");
    let mut modules = String::new();
    for name in [
        "application",
        "cursor",
        "error",
        "event",
        "event_loop",
        "icon",
        "keyboard",
        "monitor",
        "window",
        "platform_impl/web/keyboard",
        "platform_impl/web/device",
        "platform_impl/web/error",
        "platform/modifier_supplement",
        "platform/scancode",
    ] {
        let path = src.join(format!("{name}.rs"));
        println!("cargo:rerun-if-changed={}", path.display());
        let module = name
            .replace("platform_impl/web/", "web_")
            .replace("platform/", "");
        let public = !matches!(name, "cursor" | "icon") && !module.starts_with("web_");
        let scope = if public { "pub" } else { "" };
        modules.push_str(&format!(
            "#[allow(unexpected_cfgs, dead_code)] #[path = {path:?}] {scope} mod {module};\n"
        ));
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("modules.rs"), modules).unwrap();

    // Reuse just the two pure conversion functions. The remainder of this
    // module binds xkbcommon, which is not available in a browser.
    let layout = src.join("platform_impl/linux/common/xkb/keymap.rs");
    println!("cargo:rerun-if-changed={}", layout.display());
    let keymap = fs::read_to_string(layout).unwrap();
    let scancodes = &keymap[keymap.find("pub fn scancode_to_physicalkey").unwrap()
        ..keymap.find("pub fn keysym_to_key").unwrap()];
    fs::write(out.join("scancodes.rs"), scancodes).unwrap();
}
