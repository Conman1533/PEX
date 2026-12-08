use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use rand::RngExt;
use uuid::Uuid;

use crate::entity::ai::behavior::hunting::{self, Hunt};
use crate::entity::ai::target_match::TargetMatch;
use crate::entity::mob::raider;
use crate::entity::{
    Entity,
    ai::goal::{
        look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal,
        melee_attack::MeleeAttackGoal, swim::SwimGoal, wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
};

const VEX_HUNTS: &[Hunt] = &[Hunt::new(3, TargetMatch::Type(&EntityType::PLAYER), true)];

pub struct VexEntity {
    pub mob_entity: MobEntity,
    owner: Mutex<Option<Weak<dyn EntityBase>>>,
    owner_uuid: Mutex<Option<Uuid>>,
    bound_origin: Mutex<Option<BlockPos>>,
    has_limited_life: AtomicBool,
    limited_life_ticks: AtomicI32,
    flags: AtomicU8,
}

impl VexEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        *mob_entity
            .move_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Box::new(VexMoveControl::default());
        let vex = Self {
            mob_entity,
            owner: Mutex::new(None),
            owner_uuid: Mutex::new(None),
            bound_origin: Mutex::new(None),
            has_limited_life: AtomicBool::new(false),
            limited_life_ticks: AtomicI32::new(0),
            flags: AtomicU8::new(0),
        };
        let mob_arc = Arc::new(vex);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(4, Box::new(VexChargeAttackGoal));
            goal_selector.add_goal(8, Box::new(VexRandomMoveGoal));
            goal_selector.add_goal(
                9,
                Box::new(LookAtEntityGoal::new(
                    mob_weak,
                    &EntityType::PLAYER,
                    3.0,
                    1.0,
                    false,
                )),
            );

            let target_selector = &mob_arc.mob_entity.target_selector;
            target_selector.add_goal(1, raider::revenge_goal());
            // TODO: VexCopyOwnerTargetGoal at 2.
            hunting::apply(target_selector, &mob_arc.mob_entity, VEX_HUNTS);
        };

        mob_arc
    }

    /// Vanilla `Vex.setOwner`.
    pub fn set_owner(&self, owner: &Arc<dyn EntityBase>) {
        *self.owner.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(owner));
        *self
            .owner_uuid
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(owner.get_entity().entity_uuid);
    }

    /// Vanilla `Vex.getOwner`: the summoner, looked up again after a reload.
    pub fn get_owner(&self) -> Option<Arc<dyn EntityBase>> {
        let mut owner = self.owner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = owner.as_ref().and_then(Weak::upgrade) {
            return Some(found);
        }
        let uuid = (*self
            .owner_uuid
            .lock()
            .unwrap_or_else(PoisonError::into_inner))?;
        let found = self
            .mob_entity
            .living_entity
            .entity
            .world
            .load()
            .get_entity_by_uuid(uuid)?;
        *owner = Some(Arc::downgrade(&found));
        Some(found)
    }

    /// Vanilla `Vex.setBoundOrigin`: the spot its random flights stay around.
    pub fn set_bound_origin(&self, pos: Option<BlockPos>) {
        *self
            .bound_origin
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = pos;
    }

    fn bound_origin(&self) -> Option<BlockPos> {
        *self
            .bound_origin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Vanilla `Vex.setLimitedLife`: hurt by starvation every second once `ticks` run out.
    pub fn set_limited_life(&self, ticks: i32) {
        self.has_limited_life.store(true, Ordering::Relaxed);
        self.limited_life_ticks.store(ticks, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_charging(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & FLAG_IS_CHARGING != 0
    }

    pub fn set_is_charging(&self, charging: bool) {
        let old = self.flags.load(Ordering::Relaxed);
        let new = if charging {
            old | FLAG_IS_CHARGING
        } else {
            old & !FLAG_IS_CHARGING
        };
        if new != old {
            self.flags.store(new, Ordering::Relaxed);
            self.mob_entity
                .living_entity
                .entity
                .set_synced_data(tracked_data::vex::DATA_FLAGS_ID, new as i8);
        }
    }
}

fn as_vex(mob: &dyn Mob) -> Option<&VexEntity> {
    mob.cast_any().downcast_ref::<VexEntity>()
}

fn has_wanted(mob: &dyn Mob) -> bool {
    mob.get_mob_entity()
        .move_control
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .has_wanted()
}

fn set_wanted(mob: &dyn Mob, pos: Vector3<f64>, speed: f64) {
    mob.get_mob_entity()
        .move_control
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .set_wanted_position(pos.x, pos.y, pos.z, speed);
}

impl Mob for VexEntity {
    fn get_ambient_sound(&self) -> Option<pumpkin_data::sound::Sound> {
        Some(pumpkin_data::sound::Sound::EntityVexAmbient)
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn get_light_level_dependent_magic_value(&self) -> f32 {
        1.0
    }
}
