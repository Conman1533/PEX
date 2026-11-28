use crate::entity::ai::goal::random_stand::RandomStandGoal;
use crate::entity::ai::goal::run_around_like_crazy::{RideTamable, RunAroundLikeCrazyGoal};
use crate::entity::passive::animal::create_offspring;
use crate::entity::passive::horse::HORSE_AMBIENT_SOUND_INTERVAL;
use crate::entity::passive::horse::{
    HorseEntity, can_parent, handle_horse_eating, horse_or_donkey_tamed,
};
use crate::world::World;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering},
};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_nbt::compound::NbtCompound;
use uuid::Uuid;

use crate::entity::{
    Entity, EntityBase,
    ageable::{AgeableData, AgeableMob},
    ai::goal::{
        breed::BreedGoal, escape_danger::EscapeDangerGoal, follow_parent::FollowParentGoal,
        look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal, swim::SwimGoal,
        tempt::TemptGoal, wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
    passive::animal::Animal,
    player::Player,
};

pub const FLAG_TAME: u8 = 2;
pub const FLAG_SADDLE: u8 = 4;
pub const FLAG_BRED: u8 = 8;
pub const FLAG_EATING: u8 = 16;
pub const FLAG_STANDING: u8 = 32;
pub const FLAG_OPEN_MOUTH: u8 = 64;

pub struct DonkeyEntity {
    pub mob_entity: MobEntity,
    pub ageable_data: AgeableData,
    pub flags: AtomicU8,
    pub has_chest: AtomicBool,
    pub temper: AtomicI32,
    pub owner: AtomicCell<Option<Uuid>>,
    /// Vanilla `standCounter`: ticks spent rearing.
    pub stand_counter: AtomicI32,
}

impl DonkeyEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let donkey = Self {
            mob_entity,
            ageable_data: AgeableData::default(),
            flags: AtomicU8::new(0),
            has_chest: AtomicBool::new(false),
            temper: AtomicI32::new(0),
            owner: AtomicCell::new(None),
            stand_counter: AtomicI32::new(0),
        };
        let mob_arc = Arc::new(donkey);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(1, EscapeDangerGoal::new(1.2));
            let ride_weak: Weak<dyn RideTamable> = {
                let ride_arc: Arc<dyn RideTamable> = mob_arc.clone();
                Arc::downgrade(&ride_arc)
            };
            goal_selector.add_goal(
                1,
                Box::new(RunAroundLikeCrazyGoal::new(ride_weak.clone(), 1.2)),
            );
            goal_selector.add_goal(2, BreedGoal::new(1.0));
            goal_selector.add_goal(
                3,
                Box::new(TemptGoal::new(
                    1.25,
                    |_, stack| {
                        stack
                            .get_item()
                            .has_tag(&tag::Item::MINECRAFT_HORSE_TEMPT_ITEMS)
                    },
                    false,
                )),
            );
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
            pumpkin_data::tracked_data::donkey::DATA_ID_FLAGS,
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

    #[must_use]
    pub fn has_chest(&self) -> bool {
        self.has_chest.load(Ordering::Relaxed)
    }

    pub fn set_has_chest(&self, val: bool) {
        self.has_chest.store(val, Ordering::Relaxed);
        let entity = self.get_entity();
        entity.set_synced_data(pumpkin_data::tracked_data::donkey::DATA_ID_CHEST, val);
    }
}

impl AgeableMob for DonkeyEntity {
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

impl Animal for DonkeyEntity {
    fn play_eating_sound(&self) {
        crate::entity::passive::animal::play_eating_sound(
            self,
            pumpkin_data::sound::Sound::EntityDonkeyEat,
            1.0 + (rand::random::<f32>() - rand::random::<f32>()) * 0.2,
        );
    }

    fn is_food(&self, item_stack: &ItemStack) -> bool {
        item_stack.item.has_tag(&tag::Item::MINECRAFT_HORSE_FOOD)
    }

    /// Vanilla `Donkey.canMate`: with a horse or a donkey.
    fn can_mate(&self, partner: &dyn Mob) -> bool {
        partner.get_entity().entity_id != self.get_entity().entity_id
            && horse_or_donkey_tamed(partner)
                .is_some_and(|tamed| can_parent(self, self.is_tame()) && can_parent(partner, tamed))
    }

    /// Vanilla `Donkey.getBreedOffspring`: a mule with a horse.
    fn get_breed_offspring(
        &self,
        world: &Arc<World>,
        partner: &dyn Mob,
    ) -> Option<Arc<dyn EntityBase>> {
        let baby_type = if partner.cast_any().is::<HorseEntity>() {
            &EntityType::MULE
        } else {
            &EntityType::DONKEY
        };
        Some(create_offspring(&self.mob_entity, baby_type, world))
    }
}

impl RideTamable for DonkeyEntity {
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

    /// Vanilla `makeMad`: rear up (`standIfPossible`) with the angry sound.
    fn make_mad(&self) {
        if !self.is_standing() {
            self.stand_if_possible();
            self.get_entity()
                .play_sound(pumpkin_data::sound::Sound::EntityDonkeyAngry);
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

impl Mob for DonkeyEntity {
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

    /// Vanilla `AbstractHorse.aiStep`: rearing ends after 20 ticks.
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

    fn get_ambient_sound(&self) -> Option<pumpkin_data::sound::Sound> {
        Some(pumpkin_data::sound::Sound::EntityDonkeyAmbient)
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
        nbt.put_bool("ChestedHorse", self.has_chest());
        nbt.put_bool("Tame", self.is_tame());
        nbt.put_int("Temper", self.temper.load(Ordering::Relaxed));
        if let Some(owner) = self.owner.load() {
            nbt.put_uuid("Owner", owner);
        }
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.read_ageable_nbt(nbt);
        if let Some(chested) = nbt.get_bool("ChestedHorse") {
            self.set_has_chest(chested);
        }
        if let Some(tame) = nbt.get_bool("Tame") {
            self.set_tame(tame);
        }
        if let Some(temper) = nbt.get_int("Temper") {
            self.temper.store(temper, Ordering::Relaxed);
        }
        if let Some(owner) = nbt.get_uuid("Owner") {
            self.owner.store(Some(owner));
        }
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn mob_init_data_tracker(&self) {
        let entity = self.get_entity();
        let is_baby = entity.age.load(Ordering::Relaxed) < 0;
        if is_baby {
            entity.set_synced_data(pumpkin_data::tracked_data::donkey::DATA_BABY_ID, true);
        }
        entity.set_synced_data(
            pumpkin_data::tracked_data::donkey::DATA_ID_CHEST,
            self.has_chest(),
        );
        entity.set_synced_data(
            pumpkin_data::tracked_data::donkey::DATA_ID_FLAGS,
            self.flags.load(Ordering::Relaxed) as i8,
        );
    }

    fn mob_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        let item = item_stack.get_item();

        if self.is_tame() && item == &Item::CHEST && !self.has_chest() && !self.is_baby() {
            self.set_has_chest(true);
            item_stack.decrement_unless_creative(player.gamemode.load(), 1);
            let entity = self.get_entity();
            let world = entity.world.load();
            world.play_sound(
                Sound::EntityDonkeyChest,
                SoundCategory::Neutral,
                &entity.pos.load(),
            );
            return true;
        }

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

        if !self.is_baby() && !self.is_food(item_stack) {
            let world = player.world();
            let ent = &self.mob_entity.living_entity.entity;
            if let Some(vehicle) = world.get_entity_by_id(ent.entity_id)
                && let Some(passenger) = world.get_player_by_id(player.entity_id())
            {
                ent.add_passenger(vehicle, passenger as Arc<dyn EntityBase>);
                return true;
            }
        }

        if self.is_food(item_stack) {
            let used = handle_horse_eating(
                self,
                &self.temper,
                self.is_tame(),
                false,
                Sound::EntityDonkeyEat,
                player,
                item_stack.get_item(),
            );
            if used {
                item_stack.decrement_unless_creative(player.gamemode.load(), 1);
            }
            return used;
        }

        self.animal_interact(player, item_stack)
    }
}
