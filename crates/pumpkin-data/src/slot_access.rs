use crate::BlockDirection;
use serde::{Deserialize, Serialize};

const PLAYER: u8 = 1 << 6;
const ALL: u8 = (PLAYER << 1) - 1;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Port {
    Down,
    Up,
    North,
    South,
    West,
    East,
    Player,
}

impl Port {
    fn bit(self) -> u8 {
        match self {
            Self::Down => 1 << BlockDirection::Down.to_index(),
            Self::Up => 1 << BlockDirection::Up.to_index(),
            Self::North => 1 << BlockDirection::North.to_index(),
            Self::South => 1 << BlockDirection::South.to_index(),
            Self::West => 1 << BlockDirection::West.to_index(),
            Self::East => 1 << BlockDirection::East.to_index(),
            Self::Player => PLAYER,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SlotRule {
    slots: Vec<u16>,
    insert: Vec<Port>,
    extract: Vec<Port>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub insert: u8,
    pub extract: u8,
}

impl Permissions {
    pub const OPEN: Self = Self {
        insert: ALL,
        extract: ALL,
    };

    pub const fn player_insert(self) -> bool {
        self.insert & PLAYER != 0
    }

    pub const fn player_extract(self) -> bool {
        self.extract & PLAYER != 0
    }

    pub const fn automation_extract(self) -> bool {
        self.extract & (PLAYER - 1) != 0
    }

    pub const fn insert_from(self, face: BlockDirection) -> bool {
        self.insert & (1 << face.to_index()) != 0
    }

    pub const fn extract_from(self, face: BlockDirection) -> bool {
        self.extract & (1 << face.to_index()) != 0
    }
}

fn mask(ports: &[Port]) -> Result<u8, &'static str> {
    let mut bits = 0;
    for port in ports {
        let bit = port.bit();
        if bits & bit != 0 {
            return Err("duplicate slot access port");
        }
        bits |= bit;
    }
    Ok(bits)
}

pub struct SlotAccess {
    rules: Box<[Permissions]>,
    faces: [Box<[usize]>; 6],
}

impl SlotAccess {
    pub(super) fn validate(size: u16, groups: &[SlotRule]) -> Result<(), &'static str> {
        let mut seen = [false; 256];
        for group in groups {
            if group.slots.is_empty() {
                return Err("empty slot access group");
            }
            mask(&group.insert)?;
            mask(&group.extract)?;
            for &index in &group.slots {
                if index >= size
                    || index >= 256
                    || std::mem::replace(&mut seen[index as usize], true)
                {
                    return Err("invalid or duplicate slot access index");
                }
            }
        }
        Ok(())
    }

    pub fn compile(size: u16, groups: &[SlotRule]) -> Result<Option<Box<Self>>, &'static str> {
        if groups.is_empty() {
            return Ok(None);
        }
        if !(1..=256).contains(&size) {
            return Err("slot access requires a block inventory");
        }
        Self::validate(size, groups)?;
        let mut rules = vec![Permissions::OPEN; size.into()];
        for group in groups {
            let access = Permissions {
                insert: mask(&group.insert)?,
                extract: mask(&group.extract)?,
            };
            for &slot in &group.slots {
                rules[slot as usize] = access;
            }
        }
        if rules.iter().all(|&access| access == Permissions::OPEN) {
            return Ok(None);
        }
        let faces = std::array::from_fn(|index| {
            rules
                .iter()
                .enumerate()
                .filter_map(|(i, p)| ((p.insert | p.extract) & (1 << index) != 0).then_some(i))
                .collect()
        });
        Ok(Some(Box::new(Self {
            rules: rules.into_boxed_slice(),
            faces,
        })))
    }

    pub fn permissions(&self, index: usize) -> Option<Permissions> {
        self.rules.get(index).copied()
    }

    pub fn slots(&self, face: BlockDirection) -> &[usize] {
        &self.faces[face.to_index() as usize]
    }

    pub fn restrictions(&self) -> impl Iterator<Item = (usize, Permissions)> + '_ {
        self.rules
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, p)| *p != Permissions::OPEN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_and_player_are_independent() {
        let groups = serde_json::from_str::<Vec<SlotRule>>(
            r#"[
            {"slots":[7,1],"insert":["up","player"],"extract":["player"]},
            {"slots":[3],"insert":[],"extract":["player","down"]},
            {"slots":[2],"insert":[],"extract":[]},
            {"slots":[5],"insert":["north","east"],"extract":["south","west"]}
        ]"#,
        )
        .unwrap();
        let rules = SlotAccess::compile(8, &groups).unwrap().unwrap();
        assert_eq!(rules.slots(BlockDirection::Up), &[0, 1, 4, 6, 7]);
        assert_eq!(rules.slots(BlockDirection::Down), &[0, 3, 4, 6]);
        let output = rules.permissions(3).unwrap();
        assert_eq!(output.insert, 0);
        assert!(output.player_extract() && output.extract_from(BlockDirection::Down));
        assert!(!output.extract_from(BlockDirection::Up));
        let side = rules.permissions(5).unwrap();
        assert_eq!((side.insert, side.extract), (36, 24));
        assert_eq!(rules.permissions(0), Some(Permissions::OPEN));
        assert_eq!(
            rules.restrictions().map(|(n, _)| n).collect::<Vec<_>>(),
            [1, 2, 3, 5, 7]
        );
        assert!(rules.permissions(8).is_none());
        assert!(SlotAccess::compile(9, &[]).unwrap().is_none());
    }

    #[test]
    fn invalid_ports_and_overlapping_rules_are_rejected() {
        for text in [
            r#"[{"slots":[],"insert":[],"extract":[]}]"#,
            r#"[{"slots":[256],"insert":[],"extract":[]}]"#,
            r#"[{"slots":[0,0],"insert":[],"extract":[]}]"#,
            r#"[{"slots":[0],"insert":["up","up"],"extract":[]}]"#,
            r#"[{"slots":[0],"insert":[],"extract":[]},{"slots":[0],"insert":[],"extract":[]}]"#,
        ] {
            let parsed = serde_json::from_str::<Vec<SlotRule>>(text).unwrap();
            assert!(SlotAccess::compile(256, &parsed).is_err());
        }
        for text in [
            r#"[{"slots":[0],"insert":[],"extract":["all"]}]"#,
            r#"[{"slots":[0],"extract":[]}]"#,
            r#"[{"slots":[0],"insert":[],"extract":[],"owner":false}]"#,
            r#"[{"slots":[-1],"insert":[],"extract":[]}]"#,
        ] {
            assert!(serde_json::from_str::<Vec<SlotRule>>(text).is_err());
        }
    }
}
