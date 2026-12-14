//! Tag-only item table construction.
use super::*;
use horizon_world::json_file;

fn optional<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match json_file::read(path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Items {
    /// Only the block and item tags (and the enchantment registry, which the
    /// station rules and loot functions are built from), for tools that need
    /// tag membership.
    pub fn tags_only(root: &Path, overlay: &PackOverlay, defaults: &ItemDefaults) -> Result<Self> {
        let entity_tags = load_tags(root, "entity_type", overlay)?;
        let mut items = Self::tag_catalog(root, overlay, defaults, entity_tags, Vec::new())?;
        load_component_damage_registry(root, overlay, &mut items)?;
        Ok(items)
    }

    /// Both full and tag-only catalogs use the same registry snapshot. Keep it
    /// local to this load so a pack reload picks up changes to the export.
    pub(super) fn tag_catalog(
        root: &Path,
        overlay: &PackOverlay,
        defaults: &ItemDefaults,
        entity_type_tags: HashMap<String, HashSet<String>>,
        order: Vec<Arc<str>>,
    ) -> Result<Self> {
        let enchantments = Arc::new(crate::enchant::Enchantments::load_with(
            root, overlay, defaults,
        )?);
        let export = optional(&root.join("command-registries.json"))?.unwrap_or(Value::Null);
        let tags = |kind| tag_lists(root, kind, overlay, Some(&export));
        let block_tag_order = tags("block")?;
        let item_tag_order = tags("item")?;
        let fluid_tag_order = tags("fluid")?;
        Ok(Self {
            items: Default::default(),
            block_items: Default::default(),
            component_registry: component_registry(
                root,
                &export,
                &enchantments,
                &entity_type_tags,
            )?,
            component_defaults: component_defaults(defaults)?,
            mob_visibility: HashMap::new(),
            registry_order: registry_order(&export, &order),
            order,
            block_tags: tag_sets(&block_tag_order),
            item_tags: tag_sets(&item_tag_order),
            fluid_tags: tag_sets(&fluid_tag_order),
            item_tag_order,
            block_tag_order,
            fluid_tag_order,
            biome_tag_order: tags("worldgen/biome")?,
            structure_tag_order: tags("worldgen/structure")?,
            entity_type_tags: Arc::new(entity_type_tags),
            loot: Default::default(),
            predicates: Default::default(),
            songs: HashMap::new(),
            instruments: HashMap::new(),
            enchantments,
        })
    }

    /// Bind ingredient codecs to the world's frozen damage registry and reloaded tags.
    /// Do this before preparing recipes, alongside binding item damage predicates.
    pub fn bind_component_damage_catalog(
        &mut self,
        catalog: &horizon_world::damage_source::Catalog,
    ) {
        let mut ids: Vec<_> = catalog
            .entries()
            .map(|(_, entry)| entry.name.clone())
            .collect();
        ids.sort();
        let registry = Arc::make_mut(&mut self.component_registry);
        registry.by_registry.insert(
            "minecraft:damage_type".into(),
            horizon_client_core::registries::RegistryIds {
                ids,
                tags: catalog.tags().map(str::to_owned).collect(),
            },
        );
    }
}

/// Standalone catalogs have no world-owned snapshot; load their complete pack registry.
pub(super) fn load_component_damage_registry(
    root: &Path,
    overlay: &PackOverlay,
    items: &mut Items,
) -> Result<()> {
    if root.join("damage-catalog.json").exists() {
        let catalog = horizon_world::damage_source::Catalog::load(root, overlay)?;
        items.bind_component_damage_catalog(&catalog);
    }
    Ok(())
}

/// Preserve the exact loaded prototype, including native default-component changes.
fn component_defaults(
    defaults: &ItemDefaults,
) -> Result<Arc<HashMap<String, horizon_core::nbt::Compound>>> {
    defaults
        .entries()
        .iter()
        .map(|(id, value)| {
            let object = value
                .as_object()
                .ok_or_else(|| format!("{id}: component prototype is not an object"))?;
            Ok((
                id.clone(),
                horizon_core::json_nbt::json_to_compound(object)?,
            ))
        })
        .collect::<Result<_>>()
        .map(Arc::new)
}

/// Catalogs also need Block.getItem for block-tag ingredients, without full block facts.
pub(super) fn block_items(root: &Path) -> Result<HashMap<String, String>> {
    #[derive(serde::Deserialize)]
    struct Registry {
        defaults: HashMap<String, usize>,
    }
    #[derive(serde::Deserialize)]
    struct Gameplay {
        states: Vec<State>,
    }
    #[derive(serde::Deserialize)]
    struct State {
        item: Option<String>,
    }
    let open = |name: &str| match fs::File::open(root.join(name)) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let (Some(registry), Some(gameplay)) = (open("facts.json")?, open("gameplay-facts.json")?)
    else {
        return Ok(HashMap::new());
    };
    // A slice lets serde skip fields in place. Reading these tables through
    // an 8 KiB buffer also costs thousands of round trips to a WASI file worker.
    // Release the registry's bytes before reading the larger gameplay table.
    fn decode<T: serde::de::DeserializeOwned>(mut file: fs::File) -> Result<T> {
        use std::io::Read;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    let registry: Registry = decode(registry)?;
    let gameplay: Gameplay = decode(gameplay)?;
    registry
        .defaults
        .into_iter()
        .map(|(block, state)| {
            let item = gameplay
                .states
                .get(state)
                .ok_or("block default state is missing gameplay facts")?
                .item
                .as_deref()
                .unwrap_or("minecraft:air");
            Ok((block, item.to_owned()))
        })
        .collect()
}

/// Registry metadata used by ingredient component codecs at the load boundary.
fn component_registry(
    root: &Path,
    export: &Value,
    enchantments: &crate::enchant::Enchantments,
    entity_tags: &HashMap<String, HashSet<String>>,
) -> Result<Arc<horizon_client_core::registries::Registries>> {
    let mut registry = horizon_client_core::registries::Registries::default();
    registry.fill_from_export(export);
    #[derive(serde::Deserialize)]
    struct Components {
        #[serde(default, rename = "minecraft:data_component_type")]
        types: Value,
    }
    if let Some(components) = optional::<Components>(&root.join("registries.json"))?
        && let Some(entries) = components.types["entries"].as_object()
    {
        registry
            .by_registry
            .entry("minecraft:data_component_type".into())
            .or_default()
            .ids = entries.keys().cloned().collect();
    }
    registry.set_enchantment_ids(
        enchantments
            .list
            .iter()
            .map(|entry| entry.id.to_string())
            .collect(),
    );
    // The prepared entity table includes content-mod types, unlike a vanilla-only
    // command export. Re-read it for each catalog/load, including pack reload.
    type EntityTypes = std::collections::BTreeMap<String, serde::de::IgnoredAny>;
    let entity_ids = match optional::<EntityTypes>(&root.join("entity-types.json"))? {
        Some(rows) => rows
            .keys()
            .map(|name| horizon_core::identifier::Identifier::parse(name).map(|id| id.to_string()))
            .collect::<std::result::Result<Vec<_>, _>>()?,
        None => registry.ids("minecraft:entity_type").to_vec(),
    };
    let entities = registry
        .by_registry
        .entry("minecraft:entity_type".into())
        .or_default();
    entities.ids = entity_ids;
    entities.ids.sort();
    entities.ids.dedup();
    // These are the current merged pack tags, not the export's stale tag names.
    entities.tags = entity_tags.keys().cloned().collect();
    entities.tags.sort();
    // The command export is vanilla-only. World recipe loads bind their active
    // frozen catalog; standalone catalogs load the full pack/mod catalog above.
    registry.damage_types.clear();
    registry.by_registry.insert(
        "minecraft:damage_type".into(),
        horizon_client_core::registries::RegistryIds::default(),
    );
    Ok(Arc::new(registry))
}
