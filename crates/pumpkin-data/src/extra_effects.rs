//! Timed Java effects registered before worlds and connections.
use crate::effect::{MobEffectCategory, StatusEffect};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Beneficial,
    Harmful,
    Neutral,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub category: Category,
    pub color: u32,
}

static EFFECTS: OnceLock<Box<[StatusEffect]>> = OnceLock::new();

pub fn values() -> &'static [StatusEffect] {
    EFFECTS.get().map_or(&[], Box::as_ref)
}

pub fn by_id(id: u16) -> Option<&'static StatusEffect> {
    values().get(usize::from(id).checked_sub(StatusEffect::ALL.len())?)
}

pub fn by_name(name: &str) -> Option<&'static StatusEffect> {
    let table = values();
    let i = table
        .binary_search_by_key(&name, |e| e.minecraft_name)
        .ok()?;
    table.get(i)
}

pub fn install(specs: BTreeMap<String, Spec>) -> Result<(), &'static str> {
    let base = StatusEffect::ALL.len();
    if EFFECTS.get().is_some() || base + specs.len() > usize::from(u8::MAX) + 1 {
        return Err("effect registry already installed or full");
    }
    let mut names = BTreeSet::new();
    for (key, spec) in &specs {
        if !names.insert(key.replace('/', ".")) {
            return Err("multiple effects have the same translation key");
        }
        let Some((namespace, path)) = key.split_once(':') else {
            return Err("effect namespace required");
        };
        if namespace.is_empty()
            || namespace == "minecraft"
            || path.is_empty()
            || path.contains(':')
            || spec.color > 0xff_ffff
        {
            return Err("invalid effect name or color");
        }
    }
    let rows = specs
        .into_iter()
        .enumerate()
        .map(|(i, (name, spec))| {
            let translation = format!("effect.{}", name.replace([':', '/'], "."));
            StatusEffect {
                minecraft_name: name.leak(),
                id: (base + i) as u8,
                category: match spec.category {
                    Category::Beneficial => MobEffectCategory::Beneficial,
                    Category::Harmful => MobEffectCategory::Harmful,
                    Category::Neutral => MobEffectCategory::Neutral,
                },
                color: spec.color as i32,
                translation_key: translation.leak(),
                attribute_modifiers: &[],
                instantaneous: false,
                apply_sound: None,
                particle: None,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                fade_out_threshold_ticks: 0,
            }
        })
        .collect();
    EFFECTS
        .set(rows)
        .map_err(|_| "effect registry already installed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_component_impl::IDSetContent;

    #[test]
    fn native_ids_round_trip_without_aliasing_vanilla() {
        let base = StatusEffect::ALL.len();
        let spec = Spec {
            category: Category::Neutral,
            color: 0x732011,
        };
        assert!(install(BTreeMap::from([("minecraft:speed".into(), spec.clone())])).is_err());
        assert!(
            install(BTreeMap::from([
                ("unit:light/dim".into(), spec.clone()),
                ("unit:light.dim".into(), spec.clone())
            ]))
            .is_err()
        );
        assert!(
            install(
                (0..257 - base)
                    .map(|n| (format!("unit:test/{n}"), spec.clone()))
                    .collect()
            )
            .is_err()
        );
        install(BTreeMap::from([
            ("unit:speed".into(), spec.clone()),
            ("unit:light/dim".into(), spec),
        ]))
        .unwrap();
        for (i, name) in ["unit:light/dim", "unit:speed"].into_iter().enumerate() {
            let ty = StatusEffect::from_minecraft_name(name).unwrap();
            assert_eq!(usize::from(ty.id), base + i);
            assert_eq!(StatusEffect::from_id(ty.id.into()), Some(ty));
            assert_eq!(ty.color, 0x732011);
            assert!(!ty.instantaneous);
        }
        assert_eq!(values()[0].translation_key, "effect.unit.light.dim");
        assert_eq!(
            StatusEffect::from_minecraft_name("minecraft:speed"),
            Some(&StatusEffect::SPEED)
        );
        assert!(StatusEffect::from_minecraft_name("missing:speed").is_none());
        assert!(StatusEffect::from_id(u16::MAX).is_none());
    }
}
