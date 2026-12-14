//! Horizon's browser worker. The optional multiplayer bridge owns remote sockets.
#[path = "../../audio/output.rs"]
mod audio;
mod network;

use horizon_client::entry;
use horizon_mod_package::{runtime::Runtime, selection::StartupPackages};

#[link(wasm_import_module = "horizon_files")]
unsafe extern "C" {
    fn index_size() -> usize;
    fn read_index(dest: *mut u8, len: usize);
    fn read_asset(offset: usize, dest: *mut u8, len: usize);
}

fn install_assets() {
    // SAFETY: the immutable index is copied synchronously into its exact size.
    let index = unsafe {
        let mut bytes = vec![0; index_size()];
        read_index(bytes.as_mut_ptr(), bytes.len());
        bytes
    };
    horizon_core::prepared_files::bundle::install("/resources".into(), &index, |offset, bytes| {
        // SAFETY: the host writes only the provided slice and retains no pointers.
        unsafe { read_asset(offset, bytes.as_mut_ptr(), bytes.len()) }
    });
}

fn main() {
    install_assets();
    horizon_protocol::connection::browser::install(network::open);
    horizon_client::server_packs::download::set_browser_fetch(network::pack);
    horizon_client_render::audio::set_browser_output(audio::sample_rate(), audio::write);
    horizon_client_render::gfx::set_browser_instance(
        horizon_webgpu::instance,
        horizon_webgpu::limits(),
    );
    horizon_engine_slots::install_platform(horizon_engine_slots::Platform {
        install_packages: |native, content| assert!(native.is_empty() && content.is_empty()),
        install_registration_data: |_| {},
        install_parts: mod_vocab::__private::install_parts,
        profiler_is_enabled: || false,
        profiler_start: || false,
        profiler_stop: || {},
        profiler_summary: String::new,
        profiler_firefox_profile: || Err("No code mods in a browser".into()),
        profiler_rotate: |_| (Vec::new(), 0),
        profiler_trace_set: |_, _| {},
        profiler_trace_take: Vec::new,
        profiler_set_turn: |_| {},
    })
    .expect("one browser platform");
    let startup = entry::prepare();
    entry::start(
        Runtime::default(),
        |_, _| (StartupPackages::read(&[]), ()),
        entry::CodeRuntime {
            initialize: |_| {},
            refusal: |_| None,
            startup_refused: |_| false,
        },
        startup,
    );
}
