use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::EntityType;
use pumpkin_data::environment_attribute::EnvironmentAttribute;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::Sound;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::difficulty::Difficulty;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_world::chunk::ChunkHeightmapType;

use crate::entity::EntityBase;
use crate::entity::mob::raider::create_ominous_banner;
use crate::entity::player::Player;
use crate::entity::r#type::from_type;
use crate::world::World;
use crate::world::bossbar::{Bossbar, BossbarColor, BossbarDivisions};
use crate::world::natural_spawner::is_spawn_position_ok;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaidStatus {
    Ongoing,
    Victory,
    Loss,
    Stopped,
}

impl RaidStatus {
    #[must_use]
    pub const fn get_serialized_name(self) -> &'static str {
        match self {
            Self::Ongoing => "ongoing",
            Self::Victory => "victory",
            Self::Loss => "loss",
            Self::Stopped => "stopped",
        }
    }

    #[must_use]
    pub fn from_serialized_name(name: &str) -> Option<Self> {
        [Self::Ongoing, Self::Victory, Self::Loss, Self::Stopped]
            .into_iter()
            .find(|status| status.get_serialized_name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaiderType {
    Vindicator,
    Evoker,
    Pillager,
    Witch,
    Ravager,
}

impl RaiderType {
    pub const VALUES: [Self; 5] = [
        Self::Vindicator,
        Self::Evoker,
        Self::Pillager,
        Self::Witch,
        Self::Ravager,
    ];

    #[must_use]
    pub const fn entity_type(self) -> &'static EntityType {
        match self {
            Self::Vindicator => &EntityType::VINDICATOR,
            Self::Evoker => &EntityType::EVOKER,
            Self::Pillager => &EntityType::PILLAGER,
            Self::Witch => &EntityType::WITCH,
            Self::Ravager => &EntityType::RAVAGER,
        }
    }

    #[must_use]
    pub const fn spawns_per_wave(self) -> &'static [i32; 8] {
        match self {
            Self::Vindicator => &[0, 0, 2, 0, 1, 4, 2, 5],
            Self::Evoker => &[0, 0, 0, 0, 0, 1, 1, 2],
            Self::Pillager => &[0, 4, 3, 3, 4, 4, 4, 2],
            Self::Witch => &[0, 0, 0, 0, 3, 0, 0, 1],
            Self::Ravager => &[0, 0, 0, 1, 0, 1, 0, 2],
        }
    }
}

pub struct Raid {
    pub id: i32,
    pub center: BlockPos,
    pub status: RaidStatus,
    pub active: bool,
    pub started: bool,
    pub ticks_active: u64,
    pub raid_omen_level: i32,
    pub groups_spawned: i32,
    pub num_groups: i32,
    pub raid_cooldown_ticks: i32,
    pub post_raid_ticks: i32,
    pub celebration_ticks: u32,
    pub total_health: f32,
    pub bossbar: Bossbar,
    pub group_to_leader_map: HashMap<i32, Uuid>,
    pub group_raider_map: HashMap<i32, HashSet<Uuid>>,
    pub heroes_of_the_village: HashSet<Uuid>,
    pub players_in_raid: HashSet<Uuid>,
    pub wave_spawn_pos: Option<BlockPos>,
}

impl Raid {
    pub const VALID_RAID_RADIUS: f64 = 96.0;
    pub const VALID_RAID_RADIUS_SQR: f64 = 9216.0;
    pub const RAID_REMOVAL_THRESHOLD_SQR: f64 = 12544.0;
    pub const MAX_RAID_OMEN_LEVEL: i32 = 5;

    #[must_use]
    pub fn new(id: i32, center: BlockPos, difficulty: Difficulty) -> Self {
        let mut bossbar = Bossbar::new(TextComponent::translate("event.minecraft.raid", []));
        bossbar.color = BossbarColor::Red;
        bossbar.division = BossbarDivisions::Notches10;
        bossbar.health = 0.0;

        let num_groups = Self::get_num_groups(difficulty);

        Self {
            id,
            center,
            status: RaidStatus::Ongoing,
            active: true,
            started: false,
            ticks_active: 0,
            raid_omen_level: 0,
            groups_spawned: 0,
            num_groups,
            raid_cooldown_ticks: 300,
            post_raid_ticks: 0,
            celebration_ticks: 0,
            total_health: 0.0,
            bossbar,
            group_to_leader_map: HashMap::new(),
            group_raider_map: HashMap::new(),
            heroes_of_the_village: HashSet::new(),
            players_in_raid: HashSet::new(),
            wave_spawn_pos: None,
        }
    }

    /// One entry of vanilla's `raids` list: the id and `Raid.MAP_CODEC`'s fields.
    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_int("id", self.id);
        nbt.put_bool("started", self.started);
        nbt.put_bool("active", self.active);
        nbt.put_long("ticks_active", self.ticks_active as i64);
        nbt.put_int("raid_omen_level", self.raid_omen_level);
        nbt.put_int("groups_spawned", self.groups_spawned);
        nbt.put_int("cooldown_ticks", self.raid_cooldown_ticks);
        nbt.put_int("post_raid_ticks", self.post_raid_ticks);
        nbt.put_float("total_health", self.total_health);
        nbt.put_int("group_count", self.num_groups);
        nbt.put_string("status", self.status.get_serialized_name().to_string());
        nbt.put(
            "center",
            NbtTag::IntArray(vec![self.center.0.x, self.center.0.y, self.center.0.z]),
        );
        let mut heroes: Vec<&Uuid> = self.heroes_of_the_village.iter().collect();
        heroes.sort_unstable();
        nbt.put_list(
            "heroes_of_the_village",
            heroes
                .into_iter()
                .map(|uuid| NbtTag::from_uuid(*uuid))
                .collect(),
        );
        nbt
    }

    /// Reads one entry of vanilla's `raids` list. Raiders join again as their entities load.
    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Option<Self> {
        let &[x, y, z] = nbt.get_int_array("center")? else {
            return None;
        };
        let mut raid = Self::new(
            nbt.get_int("id")?,
            BlockPos::new(x, y, z),
            Difficulty::Normal,
        );
        raid.started = nbt.get_bool("started")?;
        raid.active = nbt.get_bool("active")?;
        raid.ticks_active = nbt.get_long("ticks_active")?.max(0) as u64;
        raid.raid_omen_level = nbt.get_int("raid_omen_level")?;
        raid.groups_spawned = nbt.get_int("groups_spawned")?;
        raid.raid_cooldown_ticks = nbt.get_int("cooldown_ticks")?;
        raid.post_raid_ticks = nbt.get_int("post_raid_ticks")?;
        raid.total_health = nbt.get_float("total_health")?;
        raid.num_groups = nbt.get_int("group_count")?;
        raid.status = RaidStatus::from_serialized_name(nbt.get_string("status")?)?;
        raid.heroes_of_the_village = nbt
            .get_list("heroes_of_the_village")?
            .iter()
            .filter_map(NbtTag::extract_uuid)
            .collect();
        Some(raid)
    }

    #[must_use]
    pub const fn get_num_groups(difficulty: Difficulty) -> i32 {
        match difficulty {
            Difficulty::Peaceful => 0,
            Difficulty::Easy => 3,
            Difficulty::Normal => 5,
            Difficulty::Hard => 7,
        }
    }

    #[must_use]
    pub const fn is_over(&self) -> bool {
        self.is_victory() || self.is_loss()
    }

    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        matches!(self.status, RaidStatus::Stopped)
    }

    #[must_use]
    pub const fn is_victory(&self) -> bool {
        matches!(self.status, RaidStatus::Victory)
    }

    #[must_use]
    pub const fn is_loss(&self) -> bool {
        matches!(self.status, RaidStatus::Loss)
    }

    #[must_use]
    pub const fn is_started(&self) -> bool {
        self.started
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    #[must_use]
    pub const fn get_groups_spawned(&self) -> i32 {
        self.groups_spawned
    }

    #[must_use]
    pub const fn get_raid_omen_level(&self) -> i32 {
        self.raid_omen_level
    }

    pub fn set_raid_omen_level(&mut self, level: i32) {
        self.raid_omen_level = level.clamp(0, Self::MAX_RAID_OMEN_LEVEL);
    }

    #[must_use]
    pub const fn get_enchant_odds(&self) -> f32 {
        match self.raid_omen_level {
            2 => 0.1,
            3 => 0.25,
            4 => 0.5,
            5 => 0.75,
            _ => 0.0,
        }
    }

    #[must_use]
    pub const fn has_more_waves(&self) -> bool {
        if self.has_bonus_wave() {
            !self.has_spawned_bonus_wave()
        } else {
            !self.is_final_wave()
        }
    }

    #[must_use]
    pub const fn is_final_wave(&self) -> bool {
        self.groups_spawned == self.num_groups
    }

    #[must_use]
    pub const fn has_bonus_wave(&self) -> bool {
        self.raid_omen_level > 1
    }

    #[must_use]
    pub const fn has_spawned_bonus_wave(&self) -> bool {
        self.groups_spawned > self.num_groups
    }

    #[must_use]
    pub fn should_spawn_bonus_group(&self) -> bool {
        self.is_final_wave() && self.get_total_raiders_alive() == 0 && self.has_bonus_wave()
    }

    #[must_use]
    pub fn should_spawn_group(&self) -> bool {
        self.raid_cooldown_ticks == 0
            && (self.groups_spawned < self.num_groups || self.should_spawn_bonus_group())
            && self.get_total_raiders_alive() == 0
    }

    #[must_use]
    pub fn get_total_raiders_alive(&self) -> usize {
        self.group_raider_map.values().map(HashSet::len).sum()
    }

    #[must_use]
    pub fn get_all_raiders(&self) -> HashSet<Uuid> {
        let mut set = HashSet::new();
        for wave_set in self.group_raider_map.values() {
            set.extend(wave_set);
        }
        set
    }

    pub fn stop(&mut self, world: &World) {
        self.active = false;
        self.status = RaidStatus::Stopped;
        self.remove_all_players(world);
    }

    pub fn remove_all_players(&mut self, world: &World) {
        let players = world.players.load();
        for player in players.iter() {
            if self.players_in_raid.contains(&player.gameprofile.id) {
                player.remove_bossbar(self.bossbar.uuid);
            }
        }
        self.players_in_raid.clear();
    }

    /// `omen_amplifier` is the amplifier of the player's Raid Omen, if they have one.
    /// Returns whether the omen counts as triggering the raid.
    pub fn absorb_raid_omen(&mut self, omen_amplifier: Option<u8>) -> bool {
        let Some(amplifier) = omen_amplifier else {
            return false;
        };
        self.raid_omen_level =
            (self.raid_omen_level + i32::from(amplifier) + 1).clamp(0, Self::MAX_RAID_OMEN_LEVEL);
        self.groups_spawned == 0
    }

    pub fn add_hero_of_the_village(&mut self, killer_uuid: Uuid) {
        self.heroes_of_the_village.insert(killer_uuid);
    }

    const fn get_default_num_spawns(
        &self,
        raider_type: RaiderType,
        wave: i32,
        is_bonus_wave: bool,
    ) -> i32 {
        let spawns = raider_type.spawns_per_wave();
        if is_bonus_wave {
            spawns[self.num_groups as usize]
        } else {
            spawns[wave as usize]
        }
    }

    fn get_potential_bonus_spawns(
        raider_type: RaiderType,
        wave: i32,
        difficulty: Difficulty,
        is_bonus_wave: bool,
    ) -> i32 {
        let is_easy = difficulty == Difficulty::Easy;
        let is_normal = difficulty == Difficulty::Normal;
        let bonus_spawns = match raider_type {
            RaiderType::Vindicator | RaiderType::Pillager => {
                if is_easy {
                    rand::random::<u32>() % 2
                } else if is_normal {
                    1
                } else {
                    2
                }
            }
            RaiderType::Evoker => 0,
            RaiderType::Witch => u32::from(!(is_easy || wave <= 2 || wave == 4)),
            RaiderType::Ravager => u32::from(!is_easy && is_bonus_wave),
        };
        if bonus_spawns > 0 {
            (rand::random::<u32>() % (bonus_spawns + 1)) as i32
        } else {
            0
        }
    }

    pub fn spawn_group(&mut self, world: &Arc<World>, pos: BlockPos) {
        let mut leader_set = false;
        let group_number = self.groups_spawned + 1;
        self.total_health = 0.0;
        let is_bonus_group = self.should_spawn_bonus_group();

        let difficulty = world.level_info.load().difficulty;

        for raider_type in RaiderType::VALUES {
            let num_spawns = self.get_default_num_spawns(raider_type, group_number, is_bonus_group)
                + Self::get_potential_bonus_spawns(
                    raider_type,
                    group_number,
                    difficulty,
                    is_bonus_group,
                );
            let mut ravagers_spawned = 0;

            for _ in 0..num_spawns {
                let uuid = Uuid::new_v4();
                let spawn_pos = Vector3::new(
                    f64::from(pos.0.x) + 0.5,
                    f64::from(pos.0.y) + 1.0,
                    f64::from(pos.0.z) + 0.5,
                );
                let entity_base = from_type(raider_type.entity_type(), spawn_pos, world, uuid);

                if let Some(mob) = entity_base.get_mob()
                    && let Some(raider) = mob.as_raider()
                {
                    if !leader_set && raider.can_be_leader() {
                        raider.set_patrol_leader(true);
                        let banner = create_ominous_banner();
                        let living = &mob.get_mob_entity().living_entity;
                        if let Ok(mut equipment) = living.entity_equipment.try_lock() {
                            equipment.put(&EquipmentSlot::HEAD, banner.clone());
                        }
                        living.send_equipment_changes(&[(EquipmentSlot::HEAD, banner)]);
                        self.group_to_leader_map.insert(group_number, uuid);
                        leader_set = true;
                    }
                    raider.apply_raid_buffs(self, group_number, false);
                }

                self.join_raid(group_number, uuid, &entity_base);
                world.spawn_entity_non_save(entity_base.clone());

                if *raider_type.entity_type() == EntityType::RAVAGER {
                    let mut riding_type: Option<&'static EntityType> = None;
                    if group_number == Self::get_num_groups(Difficulty::Normal) {
                        riding_type = Some(&EntityType::PILLAGER);
                    } else if group_number >= Self::get_num_groups(Difficulty::Hard) {
                        if ravagers_spawned == 0 {
                            riding_type = Some(&EntityType::EVOKER);
                        } else {
                            riding_type = Some(&EntityType::VINDICATOR);
                        }
                    }
                    ravagers_spawned += 1;

                    if let Some(riding_type) = riding_type {
                        let rider_uuid = Uuid::new_v4();
                        let rider_base = from_type(riding_type, spawn_pos, world, rider_uuid);
                        if let Some(mob) = rider_base.get_mob()
                            && let Some(raider) = mob.as_raider()
                        {
                            raider.apply_raid_buffs(self, group_number, false);
                        }
                        self.join_raid(group_number, rider_uuid, &rider_base);
                        world.spawn_entity_non_save(rider_base);
                    }
                }
            }
        }

        self.wave_spawn_pos = None;
        self.groups_spawned += 1;
        self.update_bossbar(world);
    }

    /// Vanilla `Raid.joinRaid` for a raider that is, or is about to be, in the world.
    pub fn join_raid(&mut self, wave: i32, uuid: Uuid, entity_base: &Arc<dyn EntityBase>) {
        self.group_raider_map.entry(wave).or_default().insert(uuid);

        if let Some(raider) = entity_base.get_mob().and_then(|mob| mob.as_raider()) {
            raider.get_raider_data().raid_id.store(Some(self.id));
            raider.set_wave(wave);
            raider.set_can_join_raid(true);
            raider
                .get_raider_data()
                .ticks_outside_raid
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }

        if let Some(living) = entity_base.get_living_entity() {
            self.total_health += living.health.load();
        }
    }

    /// Vanilla `Raid.findRandomSpawnPos`: a surface spot on a ring around the centre that is
    /// loaded with 10 blocks around it and where a ravager could stand, or `None`.
    ///
    /// PEX has no village sections (vanilla `ServerLevel.isVillage`), so the spot isn't kept
    /// out of the village while more than 7 seconds remain.
    #[must_use]
    pub fn find_random_spawn_pos(&self, world: &Arc<World>, max_tries: usize) -> Option<BlockPos> {
        let seconds_remaining = self.raid_cooldown_ticks / 20;
        let how_far = 0.22 * (seconds_remaining as f32) - 0.24;
        let start_angle = rand::random::<f32>() * std::f32::consts::PI * 2.0;

        for i in 0..max_tries {
            let angle = start_angle + std::f32::consts::PI * (i as f32) / 8.0;
            let spawn_x = self.center.0.x
                + (angle.cos() * 32.0 * how_far).floor() as i32
                + rand::random_range(0..3) * how_far.floor() as i32;
            let spawn_z = self.center.0.z
                + (angle.sin() * 32.0 * how_far).floor() as i32
                + rand::random_range(0..3) * how_far.floor() as i32;
            // Vanilla `getHeight(WORLD_SURFACE)` is the first block above the surface.
            let spawn_y =
                world.get_heightmap_height(ChunkHeightmapType::WorldSurface, spawn_x, spawn_z) + 1;
            if (spawn_y - self.center.0.y).abs() > 96 {
                continue;
            }
            let spawn_pos = BlockPos(Vector3::new(spawn_x, spawn_y, spawn_z));
            if !chunks_loaded(
                world,
                spawn_x - 10,
                spawn_z - 10,
                spawn_x + 10,
                spawn_z + 10,
            ) {
                continue;
            }
            let on_snow = world.get_block(&spawn_pos.down()) == &pumpkin_data::Block::SNOW
                && world.get_block_state(&spawn_pos).is_air();
            if on_snow || is_spawn_position_ok(world, &spawn_pos, &EntityType::RAVAGER) {
                return Some(spawn_pos);
            }
        }
        None
    }

    pub fn play_sound(&self, world: &World, pos: BlockPos) {
        let sound_pos = pos.to_centered_f64();
        world.play_sound_fine(
            Sound::EventRaidHorn,
            pumpkin_data::sound::SoundCategory::Neutral,
            &sound_pos,
            64.0,
            1.0,
        );
    }

    pub fn update_players(&mut self, world: &World) {
        let center_f64 = self.center.to_f64();
        let players = world.players.load();
        let nearby_players: HashSet<Uuid> = players
            .iter()
            .filter(|player| {
                let pos = player.get_entity().pos.load();
                pos.squared_distance_to_vec(&center_f64) <= Self::VALID_RAID_RADIUS_SQR
            })
            .map(|player| player.gameprofile.id)
            .collect();

        for player in players.iter() {
            let id = player.gameprofile.id;
            let was_in = self.players_in_raid.contains(&id);
            let is_in = nearby_players.contains(&id);

            if !was_in && is_in {
                player.send_bossbar(&self.bossbar);
                self.players_in_raid.insert(id);
            } else if was_in && !is_in {
                player.remove_bossbar(self.bossbar.uuid);
                self.players_in_raid.remove(&id);
            }
        }
    }

    pub fn update_living_raiders(&mut self, world: &World) {
        let center_f64 = self.center.to_f64();
        let entities = world.entities.load();

        for raiders in self.group_raider_map.values_mut() {
            let mut wave_dead = Vec::new();
            for &raider_uuid in raiders.iter() {
                let entity = entities
                    .iter()
                    .find(|e| e.get_entity().entity_uuid == raider_uuid);

                match entity {
                    Some(e) => {
                        let is_dead = e
                            .get_living_entity()
                            .is_none_or(|living| living.health.load() <= 0.0);
                        let pos = e.get_entity().pos.load();
                        let dist_sq = pos.squared_distance_to_vec(&center_f64);
                        if is_dead || dist_sq >= Self::RAID_REMOVAL_THRESHOLD_SQR {
                            wave_dead.push(raider_uuid);
                        }
                    }
                    None => {
                        wave_dead.push(raider_uuid);
                    }
                }
            }

            for uuid in wave_dead {
                raiders.remove(&uuid);
            }
        }
    }

    pub fn update_bossbar(&mut self, world: &World) {
        let living_health = self.get_health_of_living_raiders(world);
        let progress = if self.total_health > 0.0 {
            (living_health / self.total_health).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.bossbar.health = progress;

        let players = world.players.load();
        for player in players.iter() {
            if self.players_in_raid.contains(&player.gameprofile.id) {
                player.update_bossbar_health(&self.bossbar.uuid, self.bossbar.health);
                player.update_bossbar_title(&self.bossbar.uuid, self.bossbar.title.clone());
            }
        }
    }

    #[must_use]
    pub fn get_health_of_living_raiders(&self, world: &World) -> f32 {
        let mut health = 0.0;
        for raiders in self.group_raider_map.values() {
            for &uuid in raiders {
                if let Some(e) = world.get_entity_by_uuid(uuid)
                    && let Some(living) = e.get_living_entity()
                {
                    health += living.health.load();
                }
            }
        }
        health
    }

    #[allow(clippy::too_many_lines)]
    pub fn tick(&mut self, world: &Arc<World>) {
        if self.is_stopped() {
            return;
        }

        if self.status == RaidStatus::Ongoing {
            // Vanilla `Raid.tick`: a raid only runs while its centre is loaded.
            let was_active = self.active;
            self.active = chunks_loaded(
                world,
                self.center.0.x,
                self.center.0.z,
                self.center.0.x,
                self.center.0.z,
            );
            if world.level_info.load().difficulty == Difficulty::Peaceful {
                self.stop(world);
                return;
            }
            if was_active && !self.active {
                self.remove_all_players(world);
            }
            if !self.active {
                return;
            }

            self.ticks_active += 1;
            if self.ticks_active >= 48000 {
                self.stop(world);
                return;
            }

            let raiders_alive = self.get_total_raiders_alive();
            if raiders_alive == 0 && self.has_more_waves() {
                if self.raid_cooldown_ticks <= 0 {
                    if self.raid_cooldown_ticks == 0 && self.groups_spawned > 0 {
                        self.raid_cooldown_ticks = 300;
                        self.bossbar.title = TextComponent::translate("event.minecraft.raid", []);
                        return;
                    }
                } else {
                    // PEX has no entity-ticking chunk level, so a loaded spot counts as ticking.
                    let try_find = self
                        .wave_spawn_pos
                        .map_or(self.raid_cooldown_ticks % 5 == 0, |pos| {
                            !chunks_loaded(world, pos.0.x, pos.0.z, pos.0.x, pos.0.z)
                        });
                    if try_find {
                        self.wave_spawn_pos = self.find_random_spawn_pos(world, 8);
                    }

                    if self.raid_cooldown_ticks == 300 || self.raid_cooldown_ticks % 20 == 0 {
                        self.update_players(world);
                    }

                    self.raid_cooldown_ticks -= 1;
                    self.bossbar.health =
                        ((300 - self.raid_cooldown_ticks) as f32 / 300.0).clamp(0.0, 1.0);
                }
            }

            if self.ticks_active.is_multiple_of(20) {
                self.update_players(world);
                self.update_living_raiders(world);
                let alive = self.get_total_raiders_alive();
                if alive > 0 && alive <= 2 {
                    self.bossbar.title = TextComponent::translate(
                        "event.minecraft.raid.raiders_remaining",
                        [TextComponent::text(alive.to_string())],
                    );
                } else {
                    self.bossbar.title = TextComponent::translate("event.minecraft.raid", []);
                }
                self.update_bossbar(world);
            }

            // Vanilla stops the raid when a wave finds nowhere to spawn after six tries.
            let mut sound_played = false;
            let mut failed_tries = 0;
            while self.should_spawn_group() {
                if let Some(spawn_pos) = self
                    .wave_spawn_pos
                    .or_else(|| self.find_random_spawn_pos(world, 20))
                {
                    self.started = true;
                    self.spawn_group(world, spawn_pos);
                    if !sound_played {
                        self.play_sound(world, spawn_pos);
                        sound_played = true;
                    }
                } else {
                    failed_tries += 1;
                }
                if failed_tries > 5 {
                    self.stop(world);
                    break;
                }
            }

            let raiders_alive = self.get_total_raiders_alive();
            if self.is_started() && !self.has_more_waves() && raiders_alive == 0 {
                if self.post_raid_ticks < 40 {
                    self.post_raid_ticks += 1;
                } else {
                    self.status = RaidStatus::Victory;
                    let effect = Effect {
                        effect_type: &StatusEffect::HERO_OF_THE_VILLAGE,
                        duration: 48000,
                        amplifier: (self.raid_omen_level - 1).max(0) as u8,
                        ambient: false,
                        show_particles: false,
                        show_icon: true,
                        blend: true,
                    };
                    let players = world.players.load();
                    for player in players.iter() {
                        if self.heroes_of_the_village.contains(&player.gameprofile.id) {
                            player.add_effect(effect.clone());
                            player.increment_stat(
                                pumpkin_data::statistic::StatisticCategory::Custom,
                                pumpkin_data::statistic::CustomStatistic::RaidWin as i32,
                                1,
                            );
                            player.trigger_advancement(
                                crate::entity::player::advancement::trigger::AdvancementTrigger::HeroOfTheVillage,
                            );
                        }
                    }
                }
            }
        } else if self.is_over() {
            self.celebration_ticks += 1;
            if self.celebration_ticks >= 600 {
                self.stop(world);
                return;
            }

            if self.celebration_ticks.is_multiple_of(20) {
                self.update_players(world);
                if self.is_victory() {
                    self.bossbar.health = 0.0;
                    self.bossbar.title =
                        TextComponent::translate("event.minecraft.raid.victory.full", []);
                } else {
                    self.bossbar.title =
                        TextComponent::translate("event.minecraft.raid.defeat.full", []);
                }
                self.update_bossbar(world);
            }
        }
    }
}

/// A dimension's raids, vanilla's `Raids`, saved as its `data/minecraft/raids.dat`.
pub struct Raids {
    pub raid_map: HashMap<i32, Raid>,
    /// The last id handed out; vanilla starts at 1, so its first raid is 2.
    pub next_id: i32,
    pub tick_counter: u64,
}

impl Default for Raids {
    fn default() -> Self {
        Self {
            raid_map: HashMap::new(),
            next_id: 1,
            tick_counter: 0,
        }
    }
}

impl Raids {
    /// The `data` compound of vanilla's `raids.dat` (`Raids.CODEC`).
    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        let mut raids: Vec<&Raid> = self.raid_map.values().collect();
        raids.sort_unstable_by_key(|raid| raid.id);
        // `optionalFieldOf("raids", List.of())` leaves out an empty list.
        if !raids.is_empty() {
            nbt.put_list(
                "raids",
                raids
                    .into_iter()
                    .map(|raid| NbtTag::Compound(raid.to_nbt()))
                    .collect(),
            );
        }
        nbt.put_int("next_id", self.next_id);
        nbt.put_int("tick", self.tick_counter as i32);
        nbt
    }

    /// Reads the `data` compound of vanilla's `raids.dat`.
    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        let mut raids = Self {
            next_id: nbt.get_int("next_id").unwrap_or(1),
            tick_counter: nbt.get_int("tick").unwrap_or(0).max(0) as u64,
            ..Self::default()
        };
        for tag in nbt.get_list("raids").unwrap_or_default() {
            if let NbtTag::Compound(raid) = tag
                && let Some(raid) = Raid::from_nbt(raid)
            {
                raids.raid_map.insert(raid.id, raid);
            } else {
                tracing::warn!("Skipping a malformed raid: {tag:?}");
            }
        }
        raids
    }

    #[must_use]
    pub fn get(&self, raid_id: i32) -> Option<&Raid> {
        self.raid_map.get(&raid_id)
    }

    pub fn get_mut(&mut self, raid_id: i32) -> Option<&mut Raid> {
        self.raid_map.get_mut(&raid_id)
    }

    #[must_use]
    pub fn get_raid_at(&self, pos: &BlockPos) -> Option<&Raid> {
        let pos_f64 = pos.to_f64();
        self.raid_map.values().find(|r| {
            r.is_active()
                && r.center.to_f64().squared_distance_to_vec(&pos_f64)
                    <= Raid::VALID_RAID_RADIUS_SQR
        })
    }

    pub fn get_raid_at_mut(&mut self, pos: &BlockPos) -> Option<&mut Raid> {
        let pos_f64 = pos.to_f64();
        self.raid_map.values_mut().find(|r| {
            r.is_active()
                && r.center.to_f64().squared_distance_to_vec(&pos_f64)
                    <= Raid::VALID_RAID_RADIUS_SQR
        })
    }

    #[must_use]
    pub fn get_nearby_raid(&self, pos: &BlockPos, max_dist_sqr: f64) -> Option<&Raid> {
        let pos_f64 = pos.to_f64();
        let mut closest = None;
        let mut closest_dist = max_dist_sqr;

        for raid in self.raid_map.values() {
            let dist = raid.center.to_f64().squared_distance_to_vec(&pos_f64);
            if raid.is_active() && dist < closest_dist {
                closest = Some(raid);
                closest_dist = dist;
            }
        }
        closest
    }

    /// Returns the raid id and whether the omen triggered it, or `None` when no
    /// raid may start (vanilla `Raids.createOrExtendRaid`).
    pub fn create_or_extend_raid(
        &mut self,
        player: &Player,
        raid_position: BlockPos,
        world: &Arc<World>,
        omen_amplifier: Option<u8>,
    ) -> Option<(i32, bool)> {
        if player.is_spectator()
            || !world.level_info.load().game_rules.raids
            || !world
                .environment_attributes()
                .get_value_bool(EnvironmentAttribute::GameplayCanStartRaid, &raid_position)
        {
            return None;
        }
        let raid_center_pos = raid_position;

        let existing_id = self.raid_map.iter().find_map(|(&id, r)| {
            let dist = r
                .center
                .to_f64()
                .squared_distance_to_vec(&raid_center_pos.to_f64());
            (r.is_active() && dist <= Raid::VALID_RAID_RADIUS_SQR).then_some(id)
        });

        // TODO: fire the cancellable `RaidTriggerEvent` before the callers take the raids lock.
        let id = existing_id.unwrap_or_else(|| {
            self.next_id += 1;
            let id = self.next_id;
            self.raid_map.insert(
                id,
                Raid::new(id, raid_center_pos, world.level_info.load().difficulty),
            );
            id
        });
        let raid = self.raid_map.get_mut(&id)?;
        let triggered = (!raid.is_started() || raid.raid_omen_level < Raid::MAX_RAID_OMEN_LEVEL)
            && raid.absorb_raid_omen(omen_amplifier);
        Some((id, triggered))
    }

    pub fn tick(&mut self, world: &Arc<World>) {
        self.tick_counter += 1;

        let raids_enabled = world.level_info.load().game_rules.raids;
        let mut stopped_ids = Vec::new();
        for (&id, raid) in &mut self.raid_map {
            if !raids_enabled {
                raid.stop(world);
            }
            // Like vanilla, a raid that stops during its tick is removed on the next one.
            if raid.is_stopped() {
                stopped_ids.push(id);
            } else {
                raid.tick(world);
            }
        }

        for id in stopped_ids {
            if let Some(mut raid) = self.raid_map.remove(&id) {
                raid.remove_all_players(world);
            }
        }
    }
}

/// Vanilla `Level.hasChunksAt`: whether every chunk the block box touches is loaded.
fn chunks_loaded(world: &World, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool {
    (min_x >> 4..=max_x >> 4).all(|chunk_x| {
        (min_z >> 4..=max_z >> 4).all(|chunk_z| {
            world
                .level
                .loaded_chunks
                .contains_key(&Vector2::new(chunk_x, chunk_z))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vanilla_data(bytes: &[u8]) -> NbtCompound {
        let root =
            pumpkin_nbt::nbt_compress::read_gzip_compound_tag(std::io::Cursor::new(bytes)).unwrap();
        root.get_compound("data").unwrap().clone()
    }

    /// The testdata files are the overworld and nether `raids.dat` vanilla 26.3 saved in the
    /// world round trip fixture, right after a Raid Omen started a raid (id 2).
    #[test]
    fn vanilla_raids_load_and_save_unchanged() {
        let data = vanilla_data(include_bytes!("testdata/raids_overworld_vanilla_26_3.dat"));
        let raids = Raids::from_nbt(&data);
        let raid = raids.get(2).unwrap();
        assert_eq!(raid.center, BlockPos::new(104, 200, 4));
        assert_eq!((raid.num_groups, raid.raid_omen_level), (5, 1));
        assert_eq!(raid.status, RaidStatus::Ongoing);
        assert_eq!(raids.to_nbt(), data);

        let empty = vanilla_data(include_bytes!("testdata/raids_nether_vanilla_26_3.dat"));
        assert_eq!(Raids::from_nbt(&empty).to_nbt(), empty);
    }

    #[test]
    fn a_raid_part_way_through_keeps_its_wave_omen_and_heroes() {
        let mut raid = Raid::new(7, BlockPos::new(1, 64, -3), Difficulty::Hard);
        raid.started = true;
        raid.groups_spawned = 3;
        raid.raid_omen_level = 4;
        raid.ticks_active = 5_000;
        raid.status = RaidStatus::Victory;
        raid.heroes_of_the_village.insert(Uuid::from_u128(42));
        let back = Raid::from_nbt(&raid.to_nbt()).unwrap();
        assert_eq!(back.to_nbt(), raid.to_nbt());
        assert_eq!((back.groups_spawned, back.raid_omen_level), (3, 4));
        assert_eq!(back.num_groups, Raid::get_num_groups(Difficulty::Hard));
        assert!(back.heroes_of_the_village.contains(&Uuid::from_u128(42)));
    }

    fn load_empty_chunks(world: &World, center: BlockPos, radius: i32) {
        let (cx, cz) = (center.0.x >> 4, center.0.z >> 4);
        for x in cx - radius..=cx + radius {
            for z in cz - radius..=cz + radius {
                world.level.loaded_chunks.insert(
                    Vector2::new(x, z),
                    pumpkin_world::chunk::ChunkData::empty_sync(x, z),
                );
            }
        }
    }

    #[tokio::test]
    async fn a_raid_waits_while_its_centre_is_not_loaded() {
        let world = crate::world::test_world();
        let mut raid = Raid::new(2, BlockPos::new(104, 200, 4), Difficulty::Normal);
        for _ in 0..400 {
            raid.tick(&world);
        }
        assert_eq!(raid.status, RaidStatus::Ongoing);
        assert!(!raid.active);
        assert_eq!((raid.ticks_active, raid.raid_cooldown_ticks), (0, 300));
    }

    /// The world round trip fixture's raid: its centre is in the air, so its first wave finds
    /// no surface spot within 96 blocks and vanilla stops the raid when the cooldown runs out.
    #[tokio::test]
    async fn a_raid_stops_when_its_wave_has_nowhere_to_spawn() {
        let world = crate::world::test_world();
        let center = BlockPos::new(104, 200, 4);
        load_empty_chunks(&world, center, 4);
        let mut raid = Raid::new(2, center, Difficulty::Normal);
        for _ in 0..299 {
            raid.tick(&world);
        }
        assert_eq!(raid.status, RaidStatus::Ongoing);
        assert!(raid.active);
        assert_eq!((raid.ticks_active, raid.raid_cooldown_ticks), (299, 1));

        raid.tick(&world);
        assert_eq!(raid.status, RaidStatus::Stopped);
        assert_eq!(raid.groups_spawned, 0);
        assert!(!raid.started);
    }
}
