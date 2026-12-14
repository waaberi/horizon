//! Typed projection of gameplay facts. Scalar conversions deliberately retain Value's
//! permissive defaults; maps retain its last-key-wins behavior. Repeated geometry stays
//! borrowed until it is interned, rather than allocating a JSON tree for every state.
use crate::{json_file, level::GameplayStateSource};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, value::RawValue};
use std::{borrow::Cow, fmt, io, marker::PhantomData, path::Path};

/// Read and validate the document while its raw geometry is still borrowed.
/// The client can overlap validation with building the block tables. A JSON
/// error takes precedence over any errors reported by the consumer.
pub fn with_states<T, E: From<io::Error>>(
    root: &Path,
    parallel: bool,
    consume: impl FnOnce(&[Entry<'_>]) -> Result<T, E>,
) -> Result<T, E> {
    let path = root.join("gameplay-facts.json");
    let bytes = json_file::read_bytes(&path)?;
    let decode = || consume(&project(&path, &bytes)?);
    if !parallel {
        validate(&path, &bytes)?;
        return decode();
    }
    std::thread::scope(|scope| {
        let validated = scope.spawn(|| validate(&path, &bytes));
        let decoded = decode();
        validated
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        decoded
    })
}

// The benchmark times these passes separately. Loaders use with_states so
// skipped geometry is always validated before a result can escape.
#[doc(hidden)]
pub fn validate(path: &Path, bytes: &[u8]) -> io::Result<()> {
    json_file::parse::<Validate>(path, bytes).map(drop)
}

#[doc(hidden)]
pub fn project<'a>(path: &Path, bytes: &'a [u8]) -> io::Result<Vec<Entry<'a>>> {
    json_file::parse::<Gameplay<'_>>(path, bytes)?
        .states
        .0
        .ok_or_else(|| crate::compression::invalid("missing gameplay states"))
}

// RawValue skips numeric range and depth checks. A non-allocating validation pass
// keeps the original Value loader's JSON errors, even in overwritten/unused fields.
#[derive(Default)]
struct Validate;
impl<'de> Container<'de> for Validate {}
impl<'de> Deserialize<'de> for Validate {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        container(d)
    }
}

trait Container<'de>: Default {
    fn map<A: MapAccess<'de>>(mut map: A) -> Result<Self, A::Error> {
        while map.next_key::<serde::de::IgnoredAny>()?.is_some() {
            map.next_value::<Validate>()?;
        }
        Ok(Self::default())
    }
    fn seq<A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Validate>()?.is_some() {}
        Ok(Self::default())
    }
}
struct ContainerVisitor<T>(PhantomData<T>);
impl<'de, T: Container<'de>> Visitor<'de> for ContainerVisitor<T> {
    type Value = T;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON facts")
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
        T::map(map)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<T, A::Error> {
        T::seq(seq)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<T, E> {
        Ok(T::default())
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<T, E> {
        Ok(T::default())
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<T, E> {
        Ok(T::default())
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<T, E> {
        Ok(T::default())
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<T, E> {
        Ok(T::default())
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<T, E> {
        Ok(T::default())
    }
}
fn container<'de, D: Deserializer<'de>, T: Container<'de>>(d: D) -> Result<T, D::Error> {
    d.deserialize_any(ContainerVisitor(PhantomData))
}
macro_rules! read_field {
    ($map:ident, text) => {
        match $map.next_value()? {
            Text::String(s) => Some(s),
            Text::Other(_) => None,
        }
    };
    ($map:ident, typed) => {
        $map.next_value()?
    };
    ($map:ident, value($convert:expr)) => {
        ($convert)($map.next_value::<Value>()?)
    };
}
#[derive(Deserialize)]
#[serde(transparent)]
struct Key<'a>(#[serde(borrow)] Cow<'a, str>);

macro_rules! object {
    (@key $field:ident) => { stringify!($field) };
    (@key $field:ident $key:literal) => { $key };
    ($vis:vis $name:ident<$life:lifetime> {
        $($field:ident $(as $key:literal)?: $ty:ty = $default:expr => $kind:ident $(($convert:expr))?),* $(,)?
    }) => {
        $vis struct $name<$life> {
            $(pub $field: $ty,)*
            marker: PhantomData<&$life ()>,
        }
        impl Default for $name<'_> {
            fn default() -> Self { Self { $($field: $default,)* marker: PhantomData } }
        }
        impl<$life> Container<$life> for $name<$life> {
            fn map<A: MapAccess<$life>>(mut map: A) -> Result<Self, A::Error> {
                let mut result = Self::default();
                while let Some(Key(key)) = map.next_key()? {
                    match key.as_ref() {
                        $(object!(@key $field $($key)?) => {
                            result.$field = read_field!(map, $kind $(($convert))?);
                        })*
                        _ => { map.next_value::<Validate>()?; }
                    }
                }
                Ok(result)
            }
        }
        impl<$life> Deserialize<$life> for $name<$life> {
            fn deserialize<D: Deserializer<$life>>(d: D) -> Result<Self, D::Error> { container(d) }
        }
    };
}
fn number(v: Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}
fn flag(v: Value) -> bool {
    v.as_bool().unwrap_or(false)
}
fn unsigned(v: Value) -> Option<u64> {
    v.as_u64()
}

// Repeated sound, item and property names live in the document until the
// consumer interns them. Only escaped strings need a separate allocation.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text<'a> {
    String(#[serde(borrow)] Cow<'a, str>),
    Other(serde::de::IgnoredAny),
}

#[derive(Default)]
struct Entries<'a>(Option<Vec<Entry<'a>>>);
impl<'de> Container<'de> for Entries<'de> {
    fn seq<A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = seq.next_element()? {
            entries.push(entry);
        }
        Ok(Self(Some(entries)))
    }
}
impl<'de> Deserialize<'de> for Entries<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        container(d)
    }
}
object!(Gameplay<'a> { states: Entries<'a> = Entries::default() => typed });
object!(pub SoundId<'a> { id: Option<Cow<'a, str>> = None => text });
object!(pub Sound<'a> {
    volume: f64 = 1.0 => value(|v: Value| v.as_f64().unwrap_or(1.0)),
    pitch: f64 = 1.0 => value(|v: Value| v.as_f64().unwrap_or(1.0)),
    on_break as "break": SoundId<'a> = SoundId::default() => typed,
    step: SoundId<'a> = SoundId::default() => typed,
    place: SoundId<'a> = SoundId::default() => typed,
    hit: SoundId<'a> = SoundId::default() => typed,
    fall: SoundId<'a> = SoundId::default() => typed,
});
object!(pub Entry<'a> {
    id: Option<u64> = None => value(unsigned),
    emission: Value = Value::Null => typed,
    dynamic_light: bool = false => value(flag),
    dampening: Value = Value::Null => typed,
    skylight_down: bool = false => value(flag),
    shape_occlusion: bool = false => value(flag),
    can_occlude: bool = false => value(flag),
    solid_render: bool = false => value(flag),
    hardness: Value = Value::Null => typed,
    requires_tool: bool = false => value(flag),
    replaceable: bool = false => value(flag),
    random_ticks: bool = false => value(flag),
    block_entity: bool = false => value(flag),
    liquid: bool = false => value(flag),
    ignited_by_lava: bool = false => value(flag),
    push: Option<Cow<'a, str>> = None => text,
    render_shape: Option<Cow<'a, str>> = None => text,
    no_destroy_overlay: bool = false => value(flag),
    full_collision: bool = false => value(flag),
    friction: f64 = 0.0 => value(number),
    explosion_resistance: f64 = 0.0 => value(number),
    item: Option<Cow<'a, str>> = None => text,
    pick_item: Option<Cow<'a, str>> = None => text,
    sound: Sound<'a> = Sound::default() => typed,
    offset: bool = false => value(flag),
    outline_offset: Option<bool> = None => value(|v: Value| v.as_bool()),
    map_color: Option<u64> = None => value(unsigned),
    outline: Option<&'a RawValue> = None => typed,
    outline_edges: Option<&'a RawValue> = None => typed,
});

impl GameplayStateSource for Entry<'_> {
    fn flag(&self, name: &str) -> bool {
        match name {
            "replaceable" => self.replaceable,
            "random_ticks" => self.random_ticks,
            "solid_render" => self.solid_render,
            "liquid" => self.liquid,
            "block_entity" => self.block_entity,
            "ignited_by_lava" => self.ignited_by_lava,
            "can_occlude" => self.can_occlude,
            "full_collision" => self.full_collision,
            "skylight_down" => self.skylight_down,
            "requires_tool" => self.requires_tool,
            "shape_occlusion" => self.shape_occlusion,
            _ => false,
        }
    }
    fn unsigned(&self, name: &str) -> u64 {
        match name {
            "emission" => self.emission.as_u64().unwrap_or(0),
            "dampening" => self.dampening.as_u64().unwrap_or(0),
            _ => 0,
        }
    }
    fn number(&self, name: &str) -> f64 {
        match name {
            "hardness" => self.hardness.as_f64().unwrap_or(0.0),
            _ => 0.0,
        }
    }
    fn text(&self, name: &str) -> &str {
        match name {
            "push" => self.push.as_deref().unwrap_or(""),
            _ => "",
        }
    }
    fn sound_number(&self, name: &str) -> f64 {
        match name {
            "volume" => self.sound.volume,
            "pitch" => self.sound.pitch,
            _ => 1.0,
        }
    }
    fn sound_id(&self, name: &str) -> &str {
        match name {
            "place" => self.sound.place.id.as_deref().unwrap_or(""),
            "break" => self.sound.on_break.id.as_deref().unwrap_or(""),
            "fall" => self.sound.fall.id.as_deref().unwrap_or(""),
            _ => "",
        }
    }
}

#[cfg(test)]
mod tests;
