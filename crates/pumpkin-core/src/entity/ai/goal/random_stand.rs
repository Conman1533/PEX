use std::sync::Weak;

use rand::RngExt;

use super::run_around_like_crazy::RideTamable;
use super::{Controls, Goal};
use crate::entity::mob::Mob;

/// Vanilla `RandomStandGoal`: now and then a horse rears up with its ambient sound.
///
/// The wait
/// grows by one each tick from minus the ambient sound interval, and once it is positive each
/// tick has a `wait in 1000` chance of a roll that rears 1 time in 10.
pub struct RandomStandGoal {
    horse: Weak<dyn RideTamable>,
    next_stand: i32,
}

impl RandomStandGoal {
    /// `ambient_stand_interval` is vanilla `getAmbientStandInterval`, the horse's ambient sound
    /// interval, which the constructor already reads.
    #[must_use]
    pub fn new(horse: Weak<dyn RideTamable>, ambient_stand_interval: i32) -> Box<Self> {
        Box::new(Self {
            horse,
            next_stand: -ambient_stand_interval,
        })
    }
}

impl Goal for RandomStandGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        self.next_stand += 1;
        if self.next_stand > 0 && mob.get_random().random_range(0..1000) < self.next_stand {
            self.next_stand = -mob.get_ambient_sound_interval();
            let Some(horse) = self.horse.upgrade() else {
                return false;
            };
            // Vanilla `AbstractHorse.isImmobile`: eating or already rearing.
            return !horse.is_eating()
                && !horse.is_standing()
                && mob.get_random().random_range(0..10) == 0;
        }
        false
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        false
    }

    fn start(&mut self, mob: &dyn Mob) {
        if let Some(horse) = self.horse.upgrade() {
            horse.stand_if_possible();
        }
        // Vanilla `getAmbientStandSound` is the ambient sound.
        if let Some(sound) = mob.get_ambient_sound() {
            mob.make_sound(sound);
        }
    }

    fn should_run_every_tick(&self) -> bool {
        true
    }

    fn controls(&self) -> Controls {
        Controls::empty()
    }
}
