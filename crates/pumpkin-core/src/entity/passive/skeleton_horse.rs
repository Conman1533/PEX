use crate::entity::passive::horse::HORSE_AMBIENT_SOUND_INTERVAL;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering},
};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_nbt::compound::NbtCompound;
use uuid::Uuid;

use crate::entity::{
    Entity, EntityBase,
    ageable::{AgeableData, AgeableMob},
    ai::goal::{
        breed::BreedGoal,
        follow_parent::FollowParentGoal,
        look_around::RandomLookAroundGoal,
        look_at_entity::LookAtEntityGoal,
        random_stand::RandomStandGoal,
        run_around_like_crazy::{RideTamable, RunAroundLikeCrazyGoal},
        skeleton_trap::SkeletonTrapGoal,
        wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
    passive::animal::Animal,
    player::Player,
};

pub const FLAG_TAME: u8 = 2;
pub const FLAG_SADDLE: u8 = 4;
pub const FLAG_EATING: u8 = 16;
pub const FLAG_STANDING: u8 = 32;
pub const FLAG_OPEN_MOUTH: u8 = 64;

pub struct SkeletonHorseEntity {
    pub mob_entity: MobEntity,
    pub ageable_data: AgeableData,
    pub flags: AtomicU8,
    pub temper: AtomicI32,
    pub owner: AtomicCell<Option<Uuid>>,
    /// Vanilla `standCounter`: ticks spent rearing.
    pub stand_counter: AtomicI32,
    /// Vanilla `isTrap`: a lightning trap waiting for a player.
    pub trap: AtomicBool,
    /// Vanilla `trapTime`: ticks this trap has waited.
    pub trap_time: AtomicI32,
}

impl SkeletonHorseEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let horse = Self {
            mob_entity,
            ageable_data: AgeableData::default(),
            flags: AtomicU8::new(0),
            temper: AtomicI32::new(0),
            owner: AtomicCell::new(None),
            stand_counter: AtomicI32::new(0),
            trap: AtomicBool::new(false),
            trap_time: AtomicI32::new(0),
        };
        let mob_arc = Arc::new(horse);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            let ride_weak: Weak<dyn RideTamable> = {
                let ride_arc: Arc<dyn RideTamable> = mob_arc.clone();
                Arc::downgrade(&ride_arc)
            };
            goal_selector.add_goal(
                1,
                Box::new(RunAroundLikeCrazyGoal::new(ride_weak.clone(), 1.2)),
            );
            goal_selector.add_goal(2, BreedGoal::new(1.0));
            // Vanilla `SkeletonHorse.addBehaviourGoals` is empty: no float, panic or tempt.
            goal_selector.add_goal(4, Box::new(FollowParentGoal::new(1.0)));
            goal_selector.add_goal(6, Box::new(WanderAroundGoal::water_avoiding(0.7)));
            goal_selector.add_goal(
                7,
                LookAtEntityGoal::with_default(mob_weak, &EntityType::PLAYER, 6.0),
            );
            goal_selector.add_goal(8, Box::new(RandomLookAroundGoal::default()));
            goal_selector.add_goal(
                9,
                RandomStandGoal::new(ride_weak, mob_arc.get_ambient_sound_interval()),
            );
            // Vanilla `setTrap` adds this goal; it only starts while the horse is a trap.
            goal_selector.add_goal(1, SkeletonTrapGoal::new(Arc::downgrade(&mob_arc)));
        };

        mob_arc
    }

    #[must_use]
    pub fn has_flag(&self, flag: u8) -> bool {
        (self.flags.load(Ordering::Relaxed) & flag) != 0
    }

    pub fn set_flag(&self, flag: u8, val: bool) {
        let current = self.flags.load(Ordering::Relaxed);
        let new_flags = if val { current | flag } else { current & !flag };
        self.flags.store(new_flags, Ordering::Relaxed);
        let entity = self.get_entity();
        entity.set_synced_data(
            pumpkin_data::tracked_data::skeleton_horse::DATA_ID_FLAGS,
            new_flags as i8,
        );
    }

    #[must_use]
    pub fn is_tame(&self) -> bool {
        self.has_flag(FLAG_TAME)
    }

    pub fn set_tame(&self, val: bool) {
        self.set_flag(FLAG_TAME, val);
    }

    #[must_use]
    pub fn is_saddled(&self) -> bool {
        self.has_flag(FLAG_SADDLE)
    }

    pub fn set_saddled(&self, val: bool) {
        self.set_flag(FLAG_SADDLE, val);
    }

    /// Vanilla `isTrap`.
    #[must_use]
    pub fn is_trap(&self) -> bool {
        self.trap.load(Ordering::Relaxed)
    }

    /// Vanilla `setTrap`: [`SkeletonTrapGoal`] only starts while this is set.
    pub fn set_trap(&self, trap: bool) {
        self.trap.store(trap, Ordering::Relaxed);
    }
}

impl AgeableMob for SkeletonHorseEntity {
    /// Vanilla `AbstractHorse.finalizeSpawn`: a new group has a 20% baby chance.
    fn ageable_spawn_group(
        &self,
        group_data: Option<crate::entity::mob::spawn::SpawnGroupData>,
    ) -> Option<crate::entity::mob::spawn::SpawnGroupData> {
        crate::entity::mob::spawn::ageable_group_or(group_data, true, 0.2)
    }

    fn get_ageable_data(&self) -> &AgeableData {
        &self.ageable_data
    }
}

impl Animal for SkeletonHorseEntity {
    fn is_food(&self, _item_stack: &ItemStack) -> bool {
        false
    }

    /// Vanilla `AbstractHorse.canMate`: only horses, donkeys, llamas and camels override it.
    fn can_mate(&self, _partner: &dyn Mob) -> bool {
        false
    }
}

impl RideTamable for SkeletonHorseEntity {
    fn is_ride_tamed(&self) -> bool {
        self.is_tame()
    }

    fn temper(&self) -> &AtomicI32 {
        &self.temper
    }

    fn tame_with_name(&self, player: &Player) {
        self.owner.store(Some(player.gameprofile.id));
        self.set_tame(true);
    }

    /// Vanilla `makeMad`: rear up. The skeleton horse has no angry sound.
    fn make_mad(&self) {
        if !self.is_standing() {
            self.stand_if_possible();
        }
    }

    fn is_standing(&self) -> bool {
        self.has_flag(FLAG_STANDING)
    }

    fn is_eating(&self) -> bool {
        self.has_flag(FLAG_EATING)
    }

    fn stand_if_possible(&self) {
        self.stand_counter.store(1, Ordering::Relaxed);
        if self.is_eating() {
            self.set_flag(FLAG_EATING, false);
        }
        self.set_flag(FLAG_STANDING, true);
    }
}

impl Mob for SkeletonHorseEntity {
    fn mob_controlling_passenger(&self) -> Option<std::sync::Arc<dyn crate::entity::EntityBase>> {
        crate::entity::mob::saddled_player_controller(self.get_entity(), self.is_saddled()).or_else(
            || {
                crate::entity::mob::mob_rider_controller(
                    self.get_entity(),
                    self.get_mob_entity().is_no_ai(),
                )
            },
        )
    }

    fn travel(&self, _caller: &dyn crate::entity::EntityBase) -> bool {
        crate::entity::mob::player_steers(self)
    }

    fn can_rider_jump(&self) -> bool {
        self.is_saddled()
    }

    /// Vanilla `AbstractHorse.handleStartJump`: rear up and play the jump sound.
    fn handle_start_jump(&self, _power: i32) {
        self.stand_if_possible();
        self.get_entity().play_sound(Sound::EntityHorseJump);
    }

    /// Vanilla `AbstractHorse.aiStep` ends rearing after 20 ticks, and `SkeletonHorse.aiStep`
    /// removes a trap after 18000 ticks unless something requires it to persist.
    fn mob_tick(&self, _caller: &dyn EntityBase) {
        let stand = self.stand_counter.load(Ordering::Relaxed);
        if stand > 0 {
            if stand + 1 > 20 {
                self.stand_counter.store(0, Ordering::Relaxed);
                self.set_flag(FLAG_STANDING, false);
            } else {
                self.stand_counter.store(stand + 1, Ordering::Relaxed);
            }
        }
        if !self.mob_entity.persistence_required.load(Ordering::Relaxed)
            && self.is_trap()
            && self.trap_time.fetch_add(1, Ordering::Relaxed) >= 18_000
        {
            self.get_entity().remove();
        }
    }

    fn get_sound_volume(&self) -> f32 {
        0.8
    }

    fn step_sound_on(
        &self,
        world: &crate::world::World,
        pos: &pumpkin_util::math::position::BlockPos,
        block: &'static pumpkin_data::Block,
        state: &'static pumpkin_data::BlockState,
    ) -> Option<(pumpkin_data::sound::Sound, f32, f32)> {
        crate::entity::passive::horse::horse_step_sound(self, world, pos, block, state)
    }

    fn swim_sound(&self) -> pumpkin_data::sound::Sound {
        // Vanilla also counts gallops in water while ridden; riders are not simulated here.
        if self
            .get_mob_entity()
            .living_entity
            .entity
            .on_ground
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            pumpkin_data::sound::Sound::EntitySkeletonHorseStepWater
        } else {
            pumpkin_data::sound::Sound::EntitySkeletonHorseSwim
        }
    }

    fn get_ambient_sound(&self) -> Option<pumpkin_data::sound::Sound> {
        Some(if self.get_entity().is_submerged_in_water() {
            pumpkin_data::sound::Sound::EntitySkeletonHorseAmbientWater
        } else {
            pumpkin_data::sound::Sound::EntitySkeletonHorseAmbient
        })
    }

    /// Vanilla `AbstractHorse.getAmbientSoundInterval`.
    fn get_ambient_sound_interval(&self) -> i32 {
        HORSE_AMBIENT_SOUND_INTERVAL
    }

    fn as_ageable(&self) -> Option<&dyn AgeableMob> {
        Some(self)
    }

    fn as_animal(&self) -> Option<&dyn Animal> {
        Some(self)
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_ageable_nbt(nbt);
        nbt.put_bool("Tame", self.is_tame());
        nbt.put_int("Temper", self.temper.load(Ordering::Relaxed));
        if let Some(owner) = self.owner.load() {
            nbt.put_uuid("Owner", owner);
        }
        nbt.put_bool("SkeletonTrap", self.is_trap());
        nbt.put_int("SkeletonTrapTime", self.trap_time.load(Ordering::Relaxed));
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.read_ageable_nbt(nbt);
        if let Some(tame) = nbt.get_bool("Tame") {
            self.set_tame(tame);
        }
        if let Some(temper) = nbt.get_int("Temper") {
            self.temper.store(temper, Ordering::Relaxed);
        }
        if let Some(owner) = nbt.get_uuid("Owner") {
            self.owner.store(Some(owner));
        }
        self.set_trap(nbt.get_bool("SkeletonTrap").unwrap_or(false));
        self.trap_time.store(
            nbt.get_int("SkeletonTrapTime").unwrap_or(0),
            Ordering::Relaxed,
        );
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn mob_init_data_tracker(&self) {
        let entity = self.get_entity();
        let is_baby = entity.age.load(Ordering::Relaxed) < 0;
        if is_baby {
            entity.set_synced_data(
                pumpkin_data::tracked_data::skeleton_horse::DATA_BABY_ID,
                true,
            );
        }
        entity.set_synced_data(
            pumpkin_data::tracked_data::skeleton_horse::DATA_ID_FLAGS,
            self.flags.load(Ordering::Relaxed) as i8,
        );
    }

    fn mob_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        let item = item_stack.get_item();

        if self.is_tame() && item == &Item::SADDLE && !self.is_saddled() && !self.is_baby() {
            self.set_saddled(true);
            item_stack.decrement_unless_creative(player.gamemode.load(), 1);
            let entity = self.get_entity();
            let world = entity.world.load();
            world.play_sound(
                Sound::EntityHorseSaddle,
                SoundCategory::Neutral,
                &entity.pos.load(),
            );
            return true;
        }

        if !self.is_baby() {
            let world = player.world();
            let ent = &self.mob_entity.living_entity.entity;
            if let Some(vehicle) = world.get_entity_by_id(ent.entity_id)
                && let Some(passenger) = world.get_player_by_id(player.entity_id())
            {
                ent.add_passenger(vehicle, passenger as Arc<dyn EntityBase>);
                return true;
            }
        }

        self.animal_interact(player, item_stack)
    }
}
