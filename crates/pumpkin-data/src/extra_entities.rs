use crate::{
    attributes::Attributes,
    entity::{EntityAttachments, EntityType},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{LazyLock, OnceLock},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub key: String,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub eye_height: Option<f32>,
    #[serde(default)]
    pub living: bool,
    #[serde(default)]
    pub mob: bool,
    #[serde(default = "range")]
    pub tracking_range: u8,
    #[serde(default = "interval")]
    pub update_interval: u16,
}

fn range() -> u8 {
    5
}
fn interval() -> u16 {
    3
}

type AttributeValues = Box<[(Attributes, f64)]>;

static LIVING: LazyLock<AttributeValues> = LazyLock::new(|| {
    use Attributes as A;
    [
        A::MAX_HEALTH,
        A::KNOCKBACK_RESISTANCE,
        A::MOVEMENT_SPEED,
        A::ARMOR,
        A::ARMOR_TOUGHNESS,
        A::MAX_ABSORPTION,
        A::STEP_HEIGHT,
        A::SCALE,
        A::GRAVITY,
        A::SAFE_FALL_DISTANCE,
        A::FALL_DAMAGE_MULTIPLIER,
        A::JUMP_STRENGTH,
        A::ENTITY_INTERACTION_RANGE,
        A::OXYGEN_BONUS,
        A::BURNING_TIME,
        A::EXPLOSION_KNOCKBACK_RESISTANCE,
        A::WATER_MOVEMENT_EFFICIENCY,
        A::MOVEMENT_EFFICIENCY,
        A::ATTACK_KNOCKBACK,
        A::CAMERA_DISTANCE,
        A::WAYPOINT_TRANSMIT_RANGE,
        A::BOUNCINESS,
        A::AIR_DRAG_MODIFIER,
        A::FRICTION_MODIFIER,
        A::NAME_TAG_DISTANCE,
        A::BELOW_NAME_DISTANCE,
    ]
    .into_iter()
    .map(|a| {
        let base = a.default_value;
        (a, base)
    })
    .collect()
});

static MOB: LazyLock<AttributeValues> = LazyLock::new(|| {
    LIVING
        .iter()
        .cloned()
        .chain([(Attributes::FOLLOW_RANGE, 16.)])
        .collect()
});

impl Spec {
    pub fn validate(&self) -> Result<(), String> {
        let valid = |n: f32| (1.0 / 256.0..=64.0).contains(&n);
        if self.mob && !self.living {
            return Err(format!("mob requires living: true for {}", self.key));
        }
        if !valid(self.width)
            || !valid(self.height)
            || self
                .eye_height
                .is_some_and(|h| !(0.0..=self.height).contains(&h))
            || !(1..=32).contains(&self.tracking_range)
            || !(1..=1200).contains(&self.update_interval)
        {
            return Err(format!(
                "invalid dimensions or tracking settings for {}",
                self.key
            ));
        }
        Ok(())
    }

    fn build(&self, id: u16) -> EntityType {
        let name = self.key.clone().leak();
        let passenger = Box::leak(Box::new([[0.0, f64::from(self.height), 0.0]]));
        EntityType {
            id,
            resource_name: name,
            attributes: if self.mob {
                &MOB
            } else if self.living {
                &LIVING
            } else {
                &[]
            },
            dimension: [self.width, self.height],
            eye_height: self.eye_height.unwrap_or(0.85 * self.height),
            attachments: EntityAttachments {
                passenger,
                vehicle: [0.0; 3],
            },
            client_tracking_range: u32::from(self.tracking_range),
            update_interval: u32::from(self.update_interval),
            ..EntityType::INTERACTION
        }
    }
}

struct Registry {
    types: Box<[(EntityType, bool)]>,
    named: HashMap<&'static str, usize>,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

pub fn install(specs: &[Spec]) -> Result<(), String> {
    let base = EntityType::ALL.len();
    if specs.is_empty() {
        return Ok(());
    }
    if base + specs.len() > usize::from(u16::MAX) + 1
        || specs.windows(2).any(|pair| pair[0].key >= pair[1].key)
    {
        return Err("duplicate, unordered or excessive entity types".into());
    }
    for spec in specs {
        spec.validate()?;
    }
    let types: Box<[_]> = specs
        .iter()
        .enumerate()
        .map(|(i, spec)| (spec.build((base + i) as u16), spec.mob))
        .collect();
    let named = types
        .iter()
        .enumerate()
        .map(|(i, (t, _))| (t.resource_name, i))
        .collect();
    REGISTRY
        .set(Registry { types, named })
        .map_err(|_| "entity types already installed".into())
}

pub fn by_name(key: &str) -> Option<&'static EntityType> {
    let registry = REGISTRY.get()?;
    Some(&registry.types.get(*registry.named.get(key)?)?.0)
}

pub fn by_id(id: u16) -> Option<&'static EntityType> {
    Some(&registered(id)?.0)
}

pub fn is_mob(id: u16) -> bool {
    usize::from(id) >= EntityType::ALL.len() && registered(id).is_some_and(|(_, mob)| *mob)
}

fn registered(id: u16) -> Option<&'static (EntityType, bool)> {
    REGISTRY
        .get()?
        .types
        .get(usize::from(id).checked_sub(EntityType::ALL.len())?)
}

impl EntityType {
    pub fn full_key(&self) -> String {
        if usize::from(self.id) < Self::ALL.len() {
            format!("minecraft:{}", self.resource_name)
        } else {
            self.resource_name.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extra_entity_keys_and_bodies() {
        let base = EntityType::ALL.len();
        for n in 0..base {
            assert_eq!(EntityType::from_raw(n as u16).unwrap().id as usize, n);
        }
        let a: Spec =
            serde_json::from_str(r#"{"key":"aa:unit","width":0.5,"height":1.0}"#).unwrap();
        let mut b = a.clone();
        b.key = "bb:unit".into();
        b.living = true;
        b.eye_height = Some(0.75);
        assert!(install(&[b.clone(), a.clone()]).is_err());
        let mut mob = a.clone();
        mob.key = "cc:unit".into();
        mob.mob = true;
        assert!(mob.validate().is_err());
        mob.living = true;
        install(&[a, b, mob]).unwrap();
        let plain = EntityType::from_name("aa:unit").unwrap();
        let living = EntityType::from_raw((base + 1) as u16).unwrap();
        assert_eq!(plain.id as usize, base);
        assert!(plain.attributes.is_empty());
        assert!(!living.attributes.is_empty());
        let mobile = EntityType::from_name("cc:unit").unwrap();
        assert!(is_mob(mobile.id));
        assert!(!is_mob(living.id) && !is_mob(plain.id) && !is_mob(EntityType::COW.id));
        assert!(living.attributes.contains(&(Attributes::STEP_HEIGHT, 0.6)));
        assert!(
            !living
                .attributes
                .iter()
                .any(|(a, _)| a == &Attributes::FOLLOW_RANGE)
        );
        assert!(mobile.attributes.contains(&(Attributes::FOLLOW_RANGE, 16.)));
        assert_eq!(living.eye_height, 0.75);
        assert_eq!(living.full_key(), "bb:unit");
        assert_eq!(EntityType::from_name("bb:unit"), Some(living));
        assert_eq!(EntityType::from_name("minecraft:aa:unit"), None);
        assert_eq!(EntityType::from_name("unit"), None);
        assert_eq!(EntityType::COW.full_key(), "minecraft:cow");
        use crate::data_component_impl::{DataComponentImpl, EntityDataImpl};
        let mut nbt = pumpkin_nbt::NbtCompound::new();
        nbt.put_string("id", living.full_key());
        nbt.put_int("sample", 9);
        let tag = pumpkin_nbt::tag::NbtTag::Compound(nbt);
        let restored = EntityDataImpl::read_data(&tag).unwrap();
        assert_eq!(restored.get_entity_type(), Some(living));
        assert_eq!(restored.write_data(), tag);
    }
}
