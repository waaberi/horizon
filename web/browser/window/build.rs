// winit's existing Web backend needs wasm-bindgen's event loop in the DOM.
// Here the WASI game runs in a dedicated worker. Keep the upstream public API,
// event types, and key translation tables and supply only the platform backend.
use quote::ToTokens;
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
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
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
        // Keep relative and non-UTF-8 paths out of Rust source. Copy only
        // the bytes so even a read-only upstream file can be regenerated.
        let source = fs::read(path).unwrap();
        fs::write(out.join(format!("{module}.rs")), source).unwrap();
        let public = !matches!(name, "cursor" | "icon") && !module.starts_with("web_");
        let scope = if public { "pub" } else { "" };
        // These files are unmodified upstream code compiled as local modules.
        // Keep exceptions scoped to them, not the browser implementation.
        modules.push_str(&format!(
            "#[allow(unexpected_cfgs, dead_code, clippy::manual_is_multiple_of, clippy::useless_conversion)]\n\
             {scope} mod {module};\n"
        ));
    }
    fs::write(out.join("modules.rs"), modules).unwrap();

    // Reuse just the two pure conversion functions. The remainder of this
    // module binds xkbcommon, which is not available in a browser.
    let layout = src.join("platform_impl/linux/common/xkb/keymap.rs");
    println!("cargo:rerun-if-changed={}", layout.display());
    let source = fs::read_to_string(layout).unwrap();
    let keymap = syn::parse_file(&source).expect("parse winit's Linux keymap");
    let mut scancodes = String::new();
    for name in ["scancode_to_physicalkey", "physicalkey_to_scancode"] {
        let conversion = keymap
            .items
            .iter()
            .find(|item| matches!(item, syn::Item::Fn(f) if f.sig.ident == name))
            .unwrap_or_else(|| panic!("winit's Linux keymap is missing {name}"));
        scancodes.push_str(&conversion.to_token_stream().to_string());
        scancodes.push('\n');
    }
    fs::write(out.join("scancodes.rs"), scancodes).unwrap();
}
