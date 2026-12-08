//! Vanilla `Mob.finalizeSpawn`: the step run on freshly created mobs before they enter the world.

use std::sync::Arc;

use pumpkin_data::attributes::Attributes;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity_variant::{AxolotlVariant, FoxVariant, HorseVariant, RabbitVariant};
use rand::RngExt;

use crate::entity::EntityBase;
use crate::entity::ageable::AgeableMob;
use crate::entity::attributes::{Modifier, ModifierOperation};
use crate::entity::mob::MobEntity;
use crate::world::World;
use crate::world::brightness::light_level_curve;
use pumpkin_data::chunk::Biome;
use pumpkin_data::fluid::Fluid;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockAccessor;

pub(crate) const RANDOM_SPAWN_BONUS_ID: &str = "minecraft:random_spawn_bonus";

pub trait SpawnRuleLevel: BlockAccessor {
    fn world(&self) -> &World;

    fn get_sky_light_level(&self, pos: &BlockPos) -> u8;

    fn get_block_light_level(&self, pos: &BlockPos) -> u8;

    fn get_sky_darken(&self) -> u8;

    fn get_biome(&self, pos: &BlockPos) -> &'static Biome;

    fn get_fluid(&self, pos: &BlockPos) -> &'static Fluid {
        Fluid::of_block_state(self.get_block_state_id(pos))
    }

    fn get_raw_brightness(&self, pos: &BlockPos, sky_darken: u8) -> u8 {
        self.get_sky_light_level(pos)
            .saturating_sub(sky_darken)
            .max(self.get_block_light_level(pos))
    }

    fn get_max_local_raw_brightness(&self, pos: &BlockPos) -> u8 {
        self.get_raw_brightness(pos, self.get_sky_darken())
    }

    fn get_pathfinding_cost_from_light_levels(&self, pos: &BlockPos) -> f32 {
        light_level_curve(
            self.get_max_local_raw_brightness(pos),
            self.world().dimension.ambient_light,
        ) - 0.5
    }

    fn contains_any_liquid(&self, bounding_box: BoundingBox) -> bool {
        let min = BlockPos::new(
            bounding_box.min.x.floor() as i32,
            bounding_box.min.y.floor() as i32,
            bounding_box.min.z.floor() as i32,
        );
        let max = BlockPos::new(
            bounding_box.max.x.ceil() as i32 - 1,
            bounding_box.max.y.ceil() as i32 - 1,
            bounding_box.max.z.ceil() as i32 - 1,
        );
        BlockPos::iterate(min, max).any(|pos| self.get_fluid(&pos).id != Fluid::EMPTY.id)
    }

    fn is_space_empty(&self, bounding_box: BoundingBox) -> bool {
        BlockPos::iterate(bounding_box.min_block_pos(), bounding_box.max_block_pos()).all(|pos| {
            !World::check_collision(
                &bounding_box,
                pos,
                self.get_block_state(&pos),
                false,
                |_| (),
            )
        })
    }

    fn can_see_sky(&self, pos: &BlockPos) -> bool {
        let dimension = &self.world().dimension;
        pos.0.y >= dimension.min_y
            && pos.0.y < dimension.min_y + dimension.height
            && self.get_sky_light_level(pos) >= crate::world::MAX_LIGHT_LEVEL
    }
}

impl SpawnRuleLevel for World {
    fn world(&self) -> &World {
        self
    }

    fn get_sky_light_level(&self, pos: &BlockPos) -> u8 {
        Self::get_sky_light_level(self, pos)
    }

    fn get_block_light_level(&self, pos: &BlockPos) -> u8 {
        Self::get_block_light_level(self, pos).unwrap_or(0)
    }

    fn get_sky_darken(&self) -> u8 {
        Self::get_sky_darken(self) as u8
    }

    fn get_biome(&self, pos: &BlockPos) -> &'static Biome {
        Self::get_biome(self, pos)
    }

    fn get_pathfinding_cost_from_light_levels(&self, pos: &BlockPos) -> f32 {
        Self::get_pathfinding_cost_from_light_levels(self, pos)
    }

    fn contains_any_liquid(&self, bounding_box: BoundingBox) -> bool {
        Self::contains_any_liquid(self, bounding_box)
    }

    fn is_space_empty(&self, bounding_box: BoundingBox) -> bool {
        Self::is_space_empty(self, bounding_box)
    }

    fn can_see_sky(&self, pos: &BlockPos) -> bool {
        Self::can_see_sky(self, pos)
    }
}

/// State shared by every mob of one spawn group (vanilla `SpawnGroupData`).
pub enum SpawnGroupData {
    Ageable {
        group_size: u32,
        should_spawn_baby: bool,
        baby_spawn_chance: f32,
    },
    School(std::sync::Weak<dyn EntityBase>),
    TropicalFish {
        leader: std::sync::Weak<dyn EntityBase>,
        variant: i32,
    },
    /// The effect the first spider of a group rolled on hard difficulty.
    SpiderEffects(Option<&'static StatusEffect>),
    /// A llama spawn group sharing the first llama's variant.
    Llama {
        variant: pumpkin_data::entity_variant::LlamaVariant,
        group_size: u32,
    },
    /// A horse spawn group sharing the first horse's coat color.
    Horse {
        color: HorseVariant,
        group_size: u32,
    },
    /// Vanilla `FoxGroupData`: the group's variant and how many joined so far.
    Fox {
        variant: FoxVariant,
        size: u32,
    },
    Rabbit {
        variant: RabbitVariant,
        group_size: u32,
    },
    Zombie {
        is_baby: bool,
        can_spawn_jockey: bool,
    },
    Axolotl {
        types: [AxolotlVariant; 2],
        group_size: u32,
    },
}

impl MobEntity {
    /// Vanilla `Mob.finalizeSpawn`: random follow range bonus and left-handedness.
    pub fn finalize_spawn_base(&self) {
        let mut rng = rand::rng();
        {
            let mut attributes = self
                .living_entity
                .attributes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(follow_range) = attributes.get_mut(&Attributes::FOLLOW_RANGE.id)
                && !follow_range
                    .modifiers
                    .iter()
                    .any(|modifier| modifier.id == RANDOM_SPAWN_BONUS_ID)
            {
                follow_range.add_or_replace_permanent_modifier(Modifier {
                    id: RANDOM_SPAWN_BONUS_ID.to_string(),
                    // Triangle distribution around 0.
                    amount: 0.114_85 * f64::from(rng.random::<f32>() - rng.random::<f32>()),
                    operation: ModifierOperation::MultiplyBase,
                });
            }
        }
        self.set_left_handed(rng.random::<f32>() < 0.05);
    }

    /// Queues a mob to be added and mounted onto this one when it enters the world.
    pub fn add_pending_rider(&self, rider: Arc<dyn EntityBase>) {
        self.pending_riders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(rider);
    }

    /// Queues a vehicle this mob rides as its first passenger once it enters the world.
    pub fn set_pending_vehicle(&self, vehicle: Arc<dyn EntityBase>) {
        *self
            .pending_vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(vehicle);
    }

    pub(crate) fn take_pending_vehicle(&self) -> Option<Arc<dyn EntityBase>> {
        self.pending_vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    pub(crate) fn take_pending_riders(&self) -> Vec<Arc<dyn EntityBase>> {
        std::mem::take(
            &mut *self
                .pending_riders
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// Why a mob is being spawned, passed to [`finalize_spawn`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntitySpawnReason {
    Natural,
    ChunkGeneration,
    Spawner,
    Structure,
    Breeding,
    MobSummoned,
    Jockey,
    Event,
    Conversion,
    Reinforcement,
    Triggered,
    Bucket,
    SpawnItemUse,
    Command,
    Dispenser,
    Patrol,
    TrialSpawner,
    Load,
    DimensionTravel,
}

impl EntitySpawnReason {
    #[must_use]
    pub const fn is_spawner(self) -> bool {
        matches!(self, Self::Spawner | Self::TrialSpawner)
    }

    #[must_use]
    pub const fn ignores_light_requirements(self) -> bool {
        matches!(self, Self::TrialSpawner)
    }
}

/// Finalizes `entity` if it is a mob, and returns the group data for the next mob of the group.
pub fn finalize_spawn(
    entity: &Arc<dyn EntityBase>,
    world: &Arc<World>,
    reason: EntitySpawnReason,
    group_data: Option<SpawnGroupData>,
) -> Option<SpawnGroupData> {
    match entity.get_mob() {
        Some(mob) => mob.finalize_spawn(world, reason, group_data),
        None => group_data,
    }
}

impl MobEntity {
    /// Baby state kept only as a negative age and the shared baby flag (zombified piglins,
    /// which never grow up).
    pub fn set_baby_by_age(&self) {
        let entity = &self.living_entity.entity;
        entity
            .age
            .store(-24000, std::sync::atomic::Ordering::Relaxed);
        entity.set_synced_data(pumpkin_data::tracked_data::ageable_mob::DATA_BABY_ID, true);
        entity.refresh_dimensions();
    }

    /// Baby state kept as a mob's own flag and synced key (vanilla zombies and piglins), so it
    /// never ages up.
    pub fn set_baby_flag(
        &self,
        flag: &std::sync::atomic::AtomicBool,
        tracked: pumpkin_data::tracked_data::TrackedData,
        baby: bool,
    ) {
        flag.store(baby, std::sync::atomic::Ordering::Relaxed);
        let entity = &self.living_entity.entity;
        entity.set_synced_data(tracked, baby);
        // Pumpkin's negative age is what reports the Bedrock baby flag.
        entity.age.store(
            if baby { -24000 } else { 0 },
            std::sync::atomic::Ordering::Relaxed,
        );
        entity.refresh_dimensions();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering::Relaxed;

    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    use super::{AgeableGroupData, DEFAULT_BABY_SPAWN_CHANCE, finalize_spawn};
    use crate::entity::r#type::from_type;
    use crate::world::{World, test_world};

    #[test]
    fn the_first_of_a_group_is_never_a_baby() {
        let mut group = AgeableGroupData::new(true, 1.0);
        assert!(!group.roll_baby_and_grow(|| 0.0));
        assert_eq!(group.group_size, 1);
        assert!(group.roll_baby_and_grow(|| 0.0));
        assert_eq!(group.group_size, 2);
    }

    #[test]
    fn a_baby_when_the_roll_is_at_most_the_chance() {
        let mut group = AgeableGroupData::new(true, DEFAULT_BABY_SPAWN_CHANCE);
        group.group_size = 1;
        assert!(group.roll_baby_and_grow(|| 0.05));
        assert!(!group.roll_baby_and_grow(|| 0.050_001));
        assert_eq!(group.group_size, 3);
    }

    #[test]
    fn a_group_without_babies_never_rolls() {
        let mut group = AgeableGroupData::new(false, 1.0);
        let mut rolls = 0;
        for _ in 0..3 {
            assert!(!group.roll_baby_and_grow(|| {
                rolls += 1;
                0.0
            }));
        }
        assert_eq!(rolls, 0, "a group without babies rolled");
        assert_eq!(group.group_size, 3);
    }

    /// Finalizes `count` mobs of one group the way the natural spawner does. Returns whether the
    /// first was a baby, and how many babies there were in all.
    fn spawn_group(
        world: &Arc<World>,
        entity_type: &'static EntityType,
        count: usize,
    ) -> (bool, usize) {
        let mut group_data = None;
        let mut first_is_baby = false;
        let mut babies = 0;
        for i in 0..count {
            let entity = from_type(
                entity_type,
                Vector3::new(0.5, 64.0, 0.5),
                world,
                uuid::Uuid::new_v4(),
            );
            group_data = finalize_spawn(&entity, world, group_data);
            let baby = entity.get_entity().age.load(Relaxed) < 0;
            if i == 0 {
                first_is_baby = baby;
            }
            babies += usize::from(baby);
        }
        (first_is_baby, babies)
    }

    /// Vanilla `AgeableMob.finalizeSpawn` and the groups each mob hands it. The bounds are about
    /// four standard deviations either side.
    #[tokio::test]
    async fn natural_groups_spawn_babies_at_the_vanilla_rates() {
        let world = test_world();

        // The default `AgeableMobGroupData`: 5%, so about 200 of the 4000 after the first.
        let (first, calves) = spawn_group(&world, &EntityType::COW, 4001);
        assert!(!first, "the first cow of a group was a calf");
        assert!((140..=260).contains(&calves), "{calves} calves in 4000");

        // `summon` and spawn eggs pass no group, so each cow is the first of its own group and
        // never a calf.
        let summoned_calves: usize = (0..1000)
            .map(|_| spawn_group(&world, &EntityType::COW, 1).1)
            .sum();
        assert_eq!(summoned_calves, 0, "summoned cows were calves");

        // `Horse.HorseGroupData`: 5%, so about 200 of the 4000 after the first.
        let (first, foals) = spawn_group(&world, &EntityType::HORSE, 4001);
        assert!(!first, "the first horse of a group was a foal");
        assert!((140..=260).contains(&foals), "{foals} horse foals in 4000");

        // `AbstractHorse.finalizeSpawn`: 20%, so about 400 of the 2000 after the first.
        let (first, foals) = spawn_group(&world, &EntityType::DONKEY, 2001);
        assert!(!first, "the first donkey of a group was a foal");
        assert!((320..=480).contains(&foals), "{foals} donkey foals in 2000");

        // `Rabbit.RabbitGroupData`: every rabbit after the first.
        let (first, babies) = spawn_group(&world, &EntityType::RABBIT, 50);
        assert!(!first, "the first rabbit of a group was a baby");
        assert_eq!(babies, 49);

        // `AbstractVillager` and `Wolf.WolfPackData`: never.
        assert_eq!(spawn_group(&world, &EntityType::VILLAGER, 200).1, 0);
        assert_eq!(spawn_group(&world, &EntityType::WOLF, 200).1, 0);
    }
}
