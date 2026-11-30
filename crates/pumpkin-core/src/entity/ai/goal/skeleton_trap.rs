use std::sync::{Arc, Weak};

use pumpkin_data::Enchantment;
use pumpkin_data::data_component_impl::{EnchantmentsImpl, EquipmentSlot};
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;
use std::borrow::Cow;
use uuid::Uuid;

use super::{Controls, Goal};
use crate::entity::EntityBase;
use crate::entity::ageable::AgeableMob;
use crate::entity::mob::Mob;
use crate::entity::mob::equipment::{RegionalDifficulty, apply_vanilla_enchantments};
use crate::entity::mob::spawn::finalize_spawn;
use crate::entity::passive::skeleton_horse::SkeletonHorseEntity;
use crate::entity::r#type::from_type;
use crate::world::World;

/// Vanilla `SkeletonTrapGoal.LIGHTNING_INVULNERABLE_TICKS`.
const LIGHTNING_INVULNERABLE_TICKS: i32 = 60;
/// Vanilla `level.hasNearbyAlivePlayer(x, y, z, 10.0)`.
const TRIGGER_DISTANCE: f64 = 10.0;

/// Vanilla `SkeletonTrapGoal`: the lightning trap of a skeleton horse.
///
/// A trap skeleton horse waits for a living player within 10 blocks,
/// then a visual bolt strikes it, it turns into a tame adult with an armoured skeleton rider, and
/// three more skeleton horsemen spawn around it. Vanilla adds and removes the goal with
/// `setTrap`; here it stays registered and only starts while the horse is a trap.
pub struct SkeletonTrapGoal {
    horse: Weak<SkeletonHorseEntity>,
}

impl SkeletonTrapGoal {
    #[must_use]
    pub fn new(horse: Weak<SkeletonHorseEntity>) -> Box<Self> {
        Box::new(Self { horse })
    }

    fn is_trap(&self) -> bool {
        self.horse.upgrade().is_some_and(|horse| horse.is_trap())
    }
}

impl Goal for SkeletonTrapGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        if !self.is_trap() {
            return false;
        }
        let entity = mob.get_entity();
        let world = entity.world.load();
        world
            .get_nearest_player(entity.pos.load(), TRIGGER_DISTANCE, |player| {
                !player.is_spectator() && player.living_entity.entity.is_alive()
            })
            .is_some()
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        self.is_trap()
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(horse) = self.horse.upgrade() else {
            return;
        };
        let entity = mob.get_entity();
        let world = entity.world.load_full();
        let pos = entity.pos.load();
        let difficulty = RegionalDifficulty::at(&world, pos);
        horse.set_trap(false);
        horse.set_tame(true);
        horse.set_age(0);
        world.strike_lightning(pos, true);

        let Some(horse_arc) = world.get_entity_by_id(entity.entity_id) else {
            return;
        };
        let skeleton = create_skeleton(&world, pos, &difficulty);
        world.spawn_entity(skeleton.clone());
        entity.add_passenger(horse_arc, skeleton);

        for _ in 0..3 {
            let other_horse = from_type(&EntityType::SKELETON_HORSE, pos, &world, Uuid::new_v4());
            finalize_spawn(&other_horse, &world, None);
            if let Some(other) = other_horse.cast_any().downcast_ref::<SkeletonHorseEntity>() {
                prepare_spawned_mob(other.get_mob_entity());
                other.set_tame(true);
                other.set_age(0);
                let skeleton = create_skeleton(&world, pos, &difficulty);
                other.get_mob_entity().add_pending_rider(skeleton);
            }
            let other_entity = other_horse.get_entity();
            let mut rng = mob.get_random();
            let push = Vector3::new(
                triangle(&mut rng, 0.0, 1.148_5),
                0.0,
                triangle(&mut rng, 0.0, 1.148_5),
            );
            other_entity
                .velocity
                .store(other_entity.velocity.load().add(&push));
            other_entity
                .velocity_dirty
                .store(true, std::sync::atomic::Ordering::Relaxed);
            world.spawn_entity(other_horse);
        }
    }

    fn controls(&self) -> Controls {
        Controls::empty()
    }
}

/// Vanilla `RandomSource.triangle(mean, deviation)`.
fn triangle(rng: &mut impl rand::Rng, mean: f64, deviation: f64) -> f64 {
    mean + deviation * (rng.random::<f64>() - rng.random::<f64>())
}

/// What vanilla `createHorse` and `createSkeleton` both do after `setPos`.
fn prepare_spawned_mob(mob: &crate::entity::mob::MobEntity) {
    mob.living_entity.hurt_cooldown.store(
        LIGHTNING_INVULNERABLE_TICKS,
        std::sync::atomic::Ordering::Relaxed,
    );
    mob.persistence_required
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Vanilla `SkeletonTrapGoal.createSkeleton`: a finalized skeleton with an iron helmet when it has
/// no head item, and fresh spawn equipment enchantments on its weapon and helmet.
fn create_skeleton(
    world: &Arc<World>,
    pos: Vector3<f64>,
    difficulty: &RegionalDifficulty,
) -> Arc<dyn EntityBase> {
    let skeleton = from_type(&EntityType::SKELETON, pos, world, Uuid::new_v4());
    finalize_spawn(&skeleton, world, None);
    if let Some(mob) = skeleton.get_mob() {
        let mob_entity = mob.get_mob_entity();
        prepare_spawned_mob(mob_entity);
        let head_empty = mob_entity
            .living_entity
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&EquipmentSlot::HEAD)
            .is_empty();
        if head_empty {
            mob_entity.set_item_slot(&EquipmentSlot::HEAD, ItemStack::new(1, &Item::IRON_HELMET));
        }
        for slot in [EquipmentSlot::MAIN_HAND, EquipmentSlot::HEAD] {
            enchant(mob_entity, &slot, difficulty);
        }
    }
    skeleton
}

/// Vanilla `SkeletonTrapGoal.enchant`: clear the slot's enchantments, then roll the
/// `mob_spawn_equipment` provider for it.
fn enchant(
    mob_entity: &crate::entity::mob::MobEntity,
    slot: &EquipmentSlot,
    difficulty: &RegionalDifficulty,
) {
    let mut stack = mob_entity
        .living_entity
        .entity_equipment
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(slot);
    stack.set_data_component(EnchantmentsImpl {
        enchantment: Cow::Owned(Vec::<(&'static Enchantment, i32)>::new()),
    });
    apply_vanilla_enchantments(&mut stack, slot, difficulty.special_multiplier);
    mob_entity.set_item_slot(slot, stack);
}
