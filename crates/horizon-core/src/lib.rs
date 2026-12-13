//! Horizon's initial simulation primitives, targeting the Minecraft Java Edition version in [`version`].
//!
//! This is not a playable game. Differential checks cover only the operations
//! listed in docs/rust-parity.md; the rest of vanilla remains unimplemented.
#![forbid(unsafe_code)]

pub mod arm_pose;
pub mod background_writes;
pub mod biome;
pub mod bounding_box;
pub mod carving;
pub mod character_names;
pub mod chunk_shape;
pub mod color;
pub mod connection_kind;
pub mod density;
pub mod dimension;
pub mod equipment_slot;
pub mod fast_hash;
pub mod game_mode;
pub mod geometry;
pub mod identifier;
pub mod java_character;
pub mod java_hash_map;
pub mod java_number;
pub mod jmath;
pub mod json_nbt;
pub mod level_id;
pub mod level_key;
pub mod level_name;
pub mod nbt;
pub mod neighbour_update;
pub mod no_ai;
pub mod no_follow;
pub mod noise;
pub mod paletted;
pub mod position;
pub mod prepared_files;
pub mod provenance;
pub mod random;
pub mod release;
pub mod storage;
pub mod text;
pub mod ticker_seq;
pub mod ticks;
pub mod trading;
pub mod use_animation;
pub mod version;

pub use level_key::LevelKey;
pub use level_name::LevelName;
pub use version::VANILLA_VERSION;

/// Queried loot table id before a root roll finishes, or for an unnamed root.
pub const UNKNOWN_LOOT_TABLE: &str = "neoforge:unknown_loot_table";

/// WASI virtualizes one filesystem per browser instance and has no process ID.
#[cfg(target_os = "wasi")]
pub fn process_id() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        std::env::var("HORIZON_INSTANCE_ID")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
    })
}

#[cfg(not(target_os = "wasi"))]
pub use std::{env::temp_dir, process::id as process_id};

/// The browser's in-memory scratch directory is never persisted.
#[cfg(target_os = "wasi")]
pub fn temp_dir() -> std::path::PathBuf {
    std::path::PathBuf::from("/tmp")
}
