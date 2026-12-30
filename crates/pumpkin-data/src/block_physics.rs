use super::Axis;
use crate::{
    Block, BlockState, BlockStateId, Property, PropertyKey,
    block_properties::COLLISION_SHAPES,
    block_state::{
        CAN_OCCLUDE, HAS_RANDOM_TICKS, IS_FULL_CUBE, IS_LIQUID, IS_SOLID, IS_SOLID_BLOCK,
        IS_SOLID_RENDER, IS_WATERLOGGED, REPLACEABLE, TOOL_REQUIRED,
    },
    blocks::PropertySlot,
};
use pumpkin_util::math::{boundingbox::BoundingBox, vector3::Vector3};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::OnceLock};

type Cuboid = [u8; 6];
type Result<T> = std::result::Result<T, &'static str>;
const CUBE: Cuboid = [0, 0, 0, 16, 16, 16];

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FluidMode {
    #[default]
    Empty,
    Water,
    Waterlogged,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Physics {
    pub hardness: f32,
    pub resistance: f32,
    pub friction: f32,
    pub speed: f32,
    pub jump: f32,
    pub bounce_restitution: f32,
    pub fall_distance_reduction: f32,
    pub requires_tool: bool,
    pub transparent: bool,
    pub replaceable: bool,
    pub fluid: FluidMode,
    pub light: u8,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub random_ticks: bool,
    pub collision: Vec<Cuboid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<Vec<Cuboid>>,
    pub variants: Vec<Variant>,
}

impl Default for Physics {
    fn default() -> Self {
        let base = &Block::CLAY;
        Self {
            hardness: base.hardness,
            resistance: base.blast_resistance,
            friction: base.slipperiness,
            speed: base.velocity_multiplier,
            jump: base.jump_velocity_multiplier,
            bounce_restitution: base.bounce_restitution,
            fall_distance_reduction: base.fall_distance_reduction,
            requires_tool: false,
            transparent: false,
            replaceable: false,
            fluid: FluidMode::Empty,
            light: 0,
            random_ticks: false,
            collision: vec![CUBE],
            outline: None,
            variants: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub when: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub random_ticks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collision: Option<Vec<Cuboid>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<Vec<Cuboid>>,
}

#[derive(Default)]
pub(super) struct Palette {
    ids: BTreeMap<Cuboid, u16>,
    groups: BTreeMap<Vec<u16>, usize>,
    geometry: Geometry,
}

#[derive(Default)]
struct Geometry {
    boxes: Vec<BoundingBox>,
    profiles: Vec<Profile>,
}

static GEOMETRY: OnceLock<Geometry> = OnceLock::new();

#[inline]
pub(crate) fn shape(index: u16) -> BoundingBox {
    let i = usize::from(index);
    if let Some(b) = COLLISION_SHAPES.get(i) {
        *b
    } else {
        GEOMETRY.get().expect("installed geometry").boxes[i - COLLISION_SHAPES.len()]
    }
}

struct Profile {
    indices: Box<[u16]>,
    sides: u8,
    full: bool,
    solid: bool,
}

impl Profile {
    fn build(indices: &[u16], boxes: &[Cuboid]) -> Self {
        let mut rows = [0u16; 256];
        let mut low = [16u8; 3];
        let mut high = [0u8; 3];
        for b in boxes {
            for a in 0..3 {
                low[a] = low[a].min(b[a]);
                high[a] = high[a].max(b[a + 3]);
            }
            let [x, y, z, end_x, end_y, end_z] = b.map(usize::from);
            let mask = (((1u32 << end_x) - 1) ^ ((1u32 << x) - 1)) as u16;
            for j in y..end_y {
                for k in z..end_z {
                    rows[j * 16 + k] |= mask;
                }
            }
        }
        let all = |offset, step, mask| (0..16usize).all(|i| rows[offset + i * step] & mask == mask);
        let center = |y: usize| {
            [7, 8]
                .into_iter()
                .all(|z: usize| rows[y * 16 + z] & 0x180 == 0x180)
        };
        let faces = [
            all(0, 1, u16::MAX),
            all(240, 1, u16::MAX),
            all(0, 16, u16::MAX),
            all(15, 16, u16::MAX),
            rows.iter().all(|r| r & 1 != 0),
            rows.iter().all(|r| r & 0x8000 != 0),
            center(0),
            center(15),
        ];
        let sides = faces
            .into_iter()
            .enumerate()
            .fold(0u8, |bits, (i, b)| bits | (u8::from(b) << i));
        let size: [u8; 3] = std::array::from_fn(|i| high[i].saturating_sub(low[i]));
        Self {
            indices: indices.into(),
            sides,
            full: rows.iter().all(|&r| r == u16::MAX),
            solid: size[1] == 16 || size.into_iter().sum::<u8>() >= 35,
        }
    }
}

impl Palette {
    fn profile(&mut self, boxes: &[Cuboid]) -> Result<usize> {
        let mut ids = Vec::with_capacity(boxes.len());
        for &b in boxes {
            if (0..3).any(|i| b[i] >= b[i + 3] || b[i + 3] > 16) {
                return Err("box coordinates must have positive size within 0..16");
            }
            let id = if b == CUBE {
                0
            } else if let Some(&id) = self.ids.get(&b) {
                id
            } else {
                let id = u16::try_from(COLLISION_SHAPES.len() + self.geometry.boxes.len())
                    .map_err(|_| "too many distinct collision boxes")?;
                let [x, y, z, u, v, w] = b.map(|n| f64::from(n) / 16.0);
                self.geometry.boxes.push(BoundingBox::new(
                    Vector3::new(x, y, z),
                    Vector3::new(u, v, w),
                ));
                self.ids.insert(b, id);
                id
            };
            ids.push(id);
        }
        if let Some(&index) = self.groups.get(&ids) {
            return Ok(index);
        }
        let index = self.geometry.profiles.len();
        self.geometry.profiles.push(Profile::build(&ids, boxes));
        self.groups.insert(ids, index);
        Ok(index)
    }

    pub(super) fn finish(self, states: Vec<Pending>) -> Box<[BlockState]> {
        let geo = GEOMETRY.get_or_init(|| self.geometry);
        states
            .into_iter()
            .enumerate()
            .map(|(index, p)| p.resolve(geo, index))
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Pending {
    light: u8,
    random_ticks: bool,
    tool: bool,
    transparent: bool,
    extra_flags: u16,
    collision: usize,
    outline: Option<usize>,
}

impl Pending {
    fn resolve(self, geo: &'static Geometry, index: usize) -> BlockState {
        let collision = &geo.profiles[self.collision];
        let outline = &geo.profiles[self.outline.unwrap_or(self.collision)];
        let opaque = !self.transparent && collision.full && outline.full;
        let mut flags = self.extra_flags;
        if !self.transparent {
            flags |= CAN_OCCLUDE;
        }
        if opaque {
            flags |= IS_SOLID_RENDER;
        }
        if self.random_ticks {
            flags |= HAS_RANDOM_TICKS;
        }
        if self.tool {
            flags |= TOOL_REQUIRED;
        }
        if collision.solid {
            flags |= IS_SOLID;
        }
        if collision.full {
            flags |= IS_SOLID_BLOCK | IS_FULL_CUBE;
        }
        BlockState {
            id: BlockStateId::extension(index),
            state_flags: flags,
            side_flags: collision.sides,
            luminance: self.light,
            collision_shapes: &collision.indices,
            outline_shapes: &outline.indices,
            opacity: if opaque {
                15
            } else {
                u8::from(flags & IS_LIQUID != 0 || (!self.transparent && outline.full))
            },
            sound_type: Block::CLAY.default_state.sound_type,
        }
    }
}

impl Physics {
    pub(super) fn compile(
        &self,
        axes: &[Axis],
        count: usize,
        palette: &mut Palette,
    ) -> Result<(Vec<Pending>, Option<PropertySlot>)> {
        let numbers = [
            self.hardness,
            self.resistance,
            self.friction,
            self.speed,
            self.jump,
        ];
        if numbers.iter().any(|v| !v.is_finite())
            || (self.hardness < 0.0 && self.hardness != -1.0)
            || self.resistance < 0.0
            || self.friction <= 0.0
            || self.speed < 0.0
            || self.jump < 0.0
            || !(0.0..=1.0).contains(&self.bounce_restitution)
            || !(0.0..=1.0).contains(&self.fall_distance_reduction)
            || self.light > 15
        {
            return Err("invalid block physics");
        }
        let mut states = vec![
            Pending {
                light: self.light,
                random_ticks: self.random_ticks,
                tool: self.requires_tool,
                transparent: self.transparent,
                extra_flags: if self.replaceable { REPLACEABLE } else { 0 },
                collision: palette.profile(&self.collision)?,
                outline: self
                    .outline
                    .as_deref()
                    .map(|v| palette.profile(v))
                    .transpose()?,
            };
            count
        ];
        for variant in &self.variants {
            if variant.when.is_empty()
                || variant
                    .when
                    .keys()
                    .any(|key| !axes.iter().any(|a| &a.name == key))
                || (variant.light.is_none()
                    && variant.random_ticks.is_none()
                    && variant.collision.is_none()
                    && variant.outline.is_none())
                || variant.light.is_some_and(|value| value > 15)
            {
                return Err("invalid block physics variant");
            }
            let collision = variant
                .collision
                .as_deref()
                .map(|v| palette.profile(v))
                .transpose()?;
            let outline = variant
                .outline
                .as_deref()
                .map(|v| palette.profile(v))
                .transpose()?;
            let mut offsets = vec![0usize];
            for axis in axes {
                let radix = axis.values.len();
                if let Some(value) = variant.when.get(&axis.name) {
                    let digit = axis
                        .values
                        .iter()
                        .position(|v| v == value)
                        .ok_or("unknown physics property value")?;
                    for i in &mut offsets {
                        *i = *i * radix + digit;
                    }
                } else {
                    offsets = offsets
                        .iter()
                        .flat_map(|i| i * radix..(i + 1) * radix)
                        .collect();
                }
            }
            for i in offsets {
                let state = &mut states[i];
                if let Some(random) = variant.random_ticks {
                    state.random_ticks = random;
                }
                if let Some(light) = variant.light {
                    state.light = light;
                }
                if let Some(index) = collision {
                    state.collision = index;
                }
                if let Some(index) = outline {
                    state.outline = Some(index);
                }
            }
        }
        if states.iter().any(|s| {
            palette.geometry.profiles[s.outline.unwrap_or(s.collision)]
                .indices
                .is_empty()
        }) {
            return Err("a block requires an outline");
        }
        let slot = match self.fluid {
            FluidMode::Empty => None,
            FluidMode::Water => {
                for state in &mut states {
                    state.extra_flags |= IS_LIQUID;
                }
                None
            }
            FluidMode::Waterlogged => {
                let i = axes
                    .iter()
                    .position(|a| a.name == "waterlogged")
                    .ok_or("missing waterlogged property")?;
                if axes[i].values != ["true", "false"] || axes[i].default != "false" {
                    return Err("waterlogged requires values true, false and default false");
                }
                let stride = axes[i + 1..]
                    .iter()
                    .map(|a| a.values.len())
                    .product::<usize>();
                for batch in states.chunks_exact_mut(2 * stride) {
                    for state in &mut batch[..stride] {
                        state.extra_flags |= IS_WATERLOGGED | IS_LIQUID;
                    }
                }
                Some(PropertySlot {
                    key: PropertyKey::Waterlogged,
                    stride: stride as u16,
                    values: &[Property::Waterlogged(true), Property::Waterlogged(false)],
                })
            }
        };
        Ok((states, slot))
    }
}
