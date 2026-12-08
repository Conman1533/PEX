use pumpkin_data::BlockState;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::Sound;
use pumpkin_data::world::WorldEvent;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::entity::mob::equipment::RegionalDifficulty;
use crate::entity::mob::zombie::ZombieEntityBase;
use crate::entity::{
    Entity, EntityBase,
    mob::{
        Mob, MobEntity,
        spawn::{EntitySpawnReason, SpawnGroupData, finalize_spawn},
    },
    r#type::from_type,
};
use crate::world::World;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_nbt::compound::NbtCompound;
use rand::RngExt;
use uuid::Uuid;

pub struct HuskEntity {
    entity: Arc<ZombieEntityBase>,
}

impl HuskEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let entity = ZombieEntityBase::new(entity);
        let zombie = Self { entity };
        Arc::new(zombie)
    }
}

const CAMEL_HUSK_JOCKEY_CHANCE: f32 = 0.1;
const HUNGER_TICKS_PER_DIFFICULTY: i32 = 140;

impl Mob for HuskEntity {
    crate::zombie_mob_hooks!(entity);

    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        let group_data = self
            .entity
            .finalize_zombie_spawn(self, world, reason, group_data);
        let mut rng = self.get_random();
        let difficulty_modifier =
            RegionalDifficulty::at(world, self.get_entity().pos.load()).special_multiplier;
        if reason != EntitySpawnReason::Conversion {
            self.get_mob_entity().set_can_pick_up_loot(
                rng.random::<f32>() < MobEntity::MAX_PICKUP_LOOT_CHANCE * difficulty_modifier,
            );
        }
        let entity = self.get_entity();
        let pos = entity.pos.load();
        let block_pos = entity.block_pos.load();
        if group_data.is_some()
            && reason == EntitySpawnReason::Natural
            && world.is_space_empty(EntityType::CAMEL_HUSK.get_spawn_aabb(
                f64::from(block_pos.0.x) + 0.5,
                f64::from(block_pos.0.y),
                f64::from(block_pos.0.z) + 0.5,
            ))
            && rng.random::<f32>() < CAMEL_HUSK_JOCKEY_CHANCE
        {
            self.get_mob_entity().set_item_slot(
                &EquipmentSlot::MAIN_HAND,
                ItemStack::new(1, &Item::IRON_SPEAR),
            );
            let camel_husk = from_type(&EntityType::CAMEL_HUSK, pos, world, Uuid::new_v4());
            finalize_spawn(&camel_husk, world, reason, None);
            let parched = from_type(&EntityType::PARCHED, pos, world, Uuid::new_v4());
            parched.get_entity().set_rotation(entity.yaw.load(), 0.0);
            finalize_spawn(&parched, world, reason, None);
            if let Some(camel_mob) = camel_husk.get_mob() {
                camel_mob.get_mob_entity().add_pending_rider(parched);
            }
            self.get_mob_entity().set_pending_vehicle(camel_husk);
        }
        group_data
    }

    fn wants_to_pick_up(&self, stack: &ItemStack) -> bool {
        super::wants_to_pick_up(self, stack)
    }

    fn get_ambient_sound(&self) -> Option<Sound> {
        self.get_entity().entity_type.ambient_sound
    }

    fn mob_play_step_sound(&self, _pos: &BlockPos, _state: &BlockState) {
        self.play_entity_sound(Sound::EntityHuskStep, 0.15, 1.0);
    }

    fn do_hurt_target(&self, target: &dyn EntityBase) -> bool {
        if !self.entity.do_hurt_target(self, target) {
            return false;
        }
        let main_hand_empty = self
            .get_mob_entity()
            .living_entity
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&EquipmentSlot::MAIN_HAND)
            .is_empty();
        if main_hand_empty && let Some(living) = target.get_living_entity() {
            let world = self.get_entity().world.load_full();
            let difficulty =
                RegionalDifficulty::at(&world, self.get_entity().pos.load()).effective_difficulty;
            living.add_effect_with_source(
                Effect {
                    effect_type: &StatusEffect::HUNGER,
                    duration: HUNGER_TICKS_PER_DIFFICULTY * difficulty as i32,
                    amplifier: 0,
                    ambient: false,
                    show_particles: true,
                    show_icon: true,
                    blend: false,
                },
                Some(self),
            );
        }
        true
    }

    fn post_tick(&self) {
        self.entity
            .tick_drowning(self, &EntityType::ZOMBIE, WorldEvent::SoundHuskToZombie);
    }

    fn populate_default_equipment_slots(
        &self,
        world: &Arc<World>,
        difficulty: &RegionalDifficulty,
    ) {
        self.entity
            .populate_default_equipment_slots(world, difficulty);
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.entity.write_nbt(nbt);
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.entity.read_nbt(self, nbt);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use pumpkin_data::data_component_impl::EquipmentSlot;
    use pumpkin_data::entity::EntityType;
    use pumpkin_data::item::Item;
    use pumpkin_util::math::vector3::Vector3;

    use crate::entity::mob::spawn::{SpawnGroupData, finalize_spawn};
    use crate::entity::r#type::from_type;
    use crate::world::test_world;

    #[tokio::test]
    async fn a_natural_husk_group_sometimes_rides_a_camel_husk() {
        let world = test_world();
        let mut jockeys = 0;
        for _ in 0..400 {
            let husk = from_type(
                &EntityType::HUSK,
                Vector3::new(0.5, 64.0, 0.5),
                &world,
                uuid::Uuid::new_v4(),
            );
            let mob = husk.get_mob().expect("a mob");
            mob.get_mob_entity()
                .natural_spawn
                .store(true, Ordering::Relaxed);
            let group = finalize_spawn(&husk, &world, None);
            assert!(matches!(
                group,
                Some(SpawnGroupData::Husk {
                    tried_camel_husk: true
                })
            ));
            if let Some(pending) = mob.get_mob_entity().take_pending_vehicle() {
                jockeys += 1;
                assert_eq!(
                    pending.vehicle.get_entity().entity_type,
                    &EntityType::CAMEL_HUSK
                );
                assert_eq!(pending.other_riders.len(), 1);
                assert_eq!(
                    pending.other_riders[0].get_entity().entity_type,
                    &EntityType::PARCHED
                );
                let equipment = mob
                    .get_mob_entity()
                    .living_entity
                    .entity_equipment
                    .lock()
                    .unwrap();
                assert_eq!(
                    equipment.get(&EquipmentSlot::MAIN_HAND).item,
                    &Item::IRON_SPEAR
                );
            }

            // The rest of the group never tries.
            let next = from_type(
                &EntityType::HUSK,
                Vector3::new(0.5, 64.0, 0.5),
                &world,
                uuid::Uuid::new_v4(),
            );
            let next_mob = next.get_mob().expect("a mob");
            next_mob
                .get_mob_entity()
                .natural_spawn
                .store(true, Ordering::Relaxed);
            finalize_spawn(&next, &world, group);
            assert!(next_mob.get_mob_entity().take_pending_vehicle().is_none());
        }
        // 10%: about 40 of 400.
        assert!((10..100).contains(&jockeys), "{jockeys} jockeys");

        // A spawn egg husk never rides.
        let egg = from_type(
            &EntityType::HUSK,
            Vector3::new(0.5, 64.0, 0.5),
            &world,
            uuid::Uuid::new_v4(),
        );
        assert!(finalize_spawn(&egg, &world, None).is_none());
    }
}
