//! HTTP requests for server resource packs, shared by the native client
//! and the bridge that fetches them for the browser.

/// `DownloadedPackSource`'s MAX_PACK_SIZE_BYTES (250 MiB).
pub const MAX_SIZE: u64 = 262_144_000;
/// Longest wait for a connection, and for any one read from the server. The
/// queue runs batches on one thread, so a server that accepts the connection
/// and then goes silent would otherwise hold the pack screen forever.
pub const NET_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// `createDownloadHeaders`: who is downloading, with which game.
pub fn headers(name: &str, uuid: u128) -> Vec<(&'static str, String)> {
    use horizon_core::version::{RESOURCE_PACK_FORMAT, VANILLA_VERSION, VERSION_ID};
    vec![
        ("X-Minecraft-Username", name.to_owned()),
        ("X-Minecraft-UUID", format!("{uuid:032x}")),
        ("X-Minecraft-Version", VANILLA_VERSION.to_owned()),
        ("X-Minecraft-Version-ID", VERSION_ID.to_owned()),
        (
            "X-Minecraft-Pack-Format",
            format!("{}.{}", RESOURCE_PACK_FORMAT.0, RESOURCE_PACK_FORMAT.1),
        ),
        ("User-Agent", format!("Minecraft Java/{VANILLA_VERSION}")),
    ]
}
