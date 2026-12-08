use std::{
    fs::{self, File},
    io::ErrorKind,
    path::Path,
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};
use tracing::{error, info, warn};

use pumpkin_nbt::{
    compound::NbtCompound,
    nbt_compress::{read_gzip_compound_tag, write_gzip_compound_tag_to_bytes},
    tag::NbtTag,
};
use pumpkin_util::{Difficulty, world_seed::Seed};
use serde::{Deserialize, Serialize};

use crate::data::file_util::{file_name_date_now, safe_replace_or_move_file, write_and_replace};
use crate::world_info::{
    DataPacks, MAXIMUM_READABLE_WORLD_DATA_VERSION, MAXIMUM_SUPPORTED_LEVEL_VERSION,
    MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, MINIMUM_SUPPORTED_LEVEL_VERSION,
    MINIMUM_SUPPORTED_WORLD_DATA_VERSION, WorldVersion,
    data_files::{
        find_overworld_data_file, minecraft_data_dir, read_game_rules, read_wandering_trader,
        read_weather, read_world_clocks, read_world_gen_settings, write_custom_boss_events_stub,
        write_game_rules, write_random_sequences_stub, write_scheduled_events_stub,
        write_stopwatches_stub, write_wandering_trader, write_weather, write_world_clocks,
        write_world_gen_settings,
    },
    default_data_packs,
};

use super::{LevelData, WorldInfoError, WorldInfoReader, WorldInfoWriter};

pub const LEVEL_DAT_FILE_NAME: &str = "level.dat";
pub const LEVEL_DAT_BACKUP_FILE_NAME: &str = "level.dat_old";

const LEVEL_DATA_TAG: &str = "Data";
const WORLD_GEN_SETTINGS_TAG: &str = "WorldGenSettings";

/// `level.dat` keys vanilla 26.1 moved to `world_border.dat`, `difficulty_settings`, `spawn` and
/// `world_gen_settings.dat`. PEX reads them from older worlds and drops them when it saves, like
/// vanilla, which reads 26.3 `level.dat` without them.
const LEGACY_LEVEL_DAT_KEYS: [&str; 19] = [
    "BorderCenterX",
    "BorderCenterZ",
    "BorderDamagePerBlock",
    "BorderSize",
    "BorderSafeZone",
    "BorderSizeLerpTarget",
    "BorderSizeLerpTime",
    "BorderWarningBlocks",
    "BorderWarningTime",
    "Difficulty",
    "DifficultyLocked",
    "SpawnX",
    "SpawnY",
    "SpawnZ",
    "SpawnAngle",
    "SpawnYaw",
    "SpawnPitch",
    WORLD_GEN_SETTINGS_TAG,
    // Older PEX kept the next map id here; maps/last_id.dat holds it now.
    "map_id",
];

/// Keeps two saves from interleaving, which could make one read `level.dat` while the other has
/// moved it to `level.dat_old`. Vanilla saves level data only on the server thread.
static LEVEL_DAT_SAVE_LOCK: Mutex<()> = Mutex::new(());

pub struct AnvilLevelInfo;

fn check_data_version(data: &NbtCompound) -> Result<(), WorldInfoError> {
    let Some(data_version) = data.get_int("DataVersion") else {
        error!(
            "The level.dat file does not have a data version! This means it is either corrupt or very old (read unsupported)"
        );
        return Err(WorldInfoError::DeserializationError(
            "Missing DataVersion".into(),
        ));
    };

    if (MINIMUM_SUPPORTED_WORLD_DATA_VERSION..=MAXIMUM_READABLE_WORLD_DATA_VERSION)
        .contains(&data_version)
    {
        Ok(())
    } else {
        Err(WorldInfoError::UnsupportedDataVersion(data_version))
    }
}

fn check_level_version(data: &NbtCompound) -> Result<(), WorldInfoError> {
    let Some(level_version) = data.get_int("version") else {
        error!(
            "The level.dat file does not have a level version! This means it is either corrupt or very old (read unsupported)"
        );
        return Err(WorldInfoError::DeserializationError(
            "Missing version".into(),
        ));
    };

    if (MINIMUM_SUPPORTED_LEVEL_VERSION..=MAXIMUM_SUPPORTED_LEVEL_VERSION).contains(&level_version)
    {
        Ok(())
    } else {
        Err(WorldInfoError::UnsupportedLevelVersion(level_version))
    }
}

const fn difficulty_from_id(id: i8) -> Option<Difficulty> {
    match id {
        0 => Some(Difficulty::Peaceful),
        1 => Some(Difficulty::Easy),
        2 => Some(Difficulty::Normal),
        3 => Some(Difficulty::Hard),
        _ => None,
    }
}

fn strings_from_nbt(tags: &[NbtTag]) -> Vec<String> {
    tags.iter()
        .filter_map(|tag| tag.extract_string().map(ToString::to_string))
        .collect()
}

fn strings_to_nbt(values: &[String]) -> Vec<NbtTag> {
    values
        .iter()
        .map(|value| NbtTag::from(value.as_str()))
        .collect()
}

fn world_version_from_nbt(version: &NbtCompound) -> WorldVersion {
    let mut world_version = WorldVersion::default();
    if let Some(name) = version.get_string("Name") {
        world_version.name = name.to_string();
    }
    if let Some(id) = version.get_int("Id") {
        world_version.id = id;
    }
    if let Some(snapshot) = version.get_bool("Snapshot") {
        world_version.snapshot = snapshot;
    }
    if let Some(series) = version.get_string("Series") {
        world_version.series = series.to_string();
    }
    world_version
}

fn world_version_to_nbt(version: &WorldVersion) -> NbtCompound {
    let mut compound = NbtCompound::new();
    compound.put_string("Name", version.name.clone());
    compound.put_int("Id", version.id);
    compound.put_bool("Snapshot", version.snapshot);
    compound.put_string("Series", version.series.clone());
    compound
}

fn data_packs_from_nbt(packs: &NbtCompound) -> DataPacks {
    let mut data_packs = default_data_packs();
    if let Some(disabled) = packs.get_list("Disabled") {
        data_packs.disabled = strings_from_nbt(disabled);
    }
    if let Some(enabled) = packs.get_list("Enabled") {
        data_packs.enabled = strings_from_nbt(enabled);
    }
    data_packs
}

fn data_packs_to_nbt(packs: &DataPacks) -> NbtCompound {
    let mut compound = NbtCompound::new();
    compound.put_list("Disabled", strings_to_nbt(&packs.disabled));
    compound.put_list("Enabled", strings_to_nbt(&packs.enabled));
    compound
}

fn stored_world_seed(level_folder: &Path, data: &NbtCompound) -> Option<i64> {
    read_world_gen_settings(level_folder)
        .map(|settings| settings.seed)
        .or_else(|| {
            data.get_compound(WORLD_GEN_SETTINGS_TAG)
                .and_then(|settings| settings.get_long("seed"))
        })
}

fn update_world_border_from_nbt(level_data: &mut LevelData, data: &NbtCompound) {
    level_data.legacy_border = LEGACY_LEVEL_DAT_KEYS[..9].iter().any(|key| data.has(key));
    if let Some(border_center_x) = data.get_double("BorderCenterX") {
        level_data.border_center_x = border_center_x;
    }
    if let Some(border_center_z) = data.get_double("BorderCenterZ") {
        level_data.border_center_z = border_center_z;
    }
    if let Some(border_damage_per_block) = data.get_double("BorderDamagePerBlock") {
        level_data.border_damage_per_block = border_damage_per_block;
    }
    if let Some(border_size) = data.get_double("BorderSize") {
        level_data.border_size = border_size;
    }
    if let Some(border_safe_zone) = data.get_double("BorderSafeZone") {
        level_data.border_safe_zone = border_safe_zone;
    }
    if let Some(border_size_lerp_target) = data.get_double("BorderSizeLerpTarget") {
        level_data.border_size_lerp_target = border_size_lerp_target;
    }
    if let Some(border_size_lerp_time) = data.get_long("BorderSizeLerpTime") {
        level_data.border_size_lerp_time = border_size_lerp_time;
    }
    if let Some(border_warning_blocks) = data.get_double("BorderWarningBlocks") {
        level_data.border_warning_blocks = border_warning_blocks;
    }
    if let Some(border_warning_time) = data.get_double("BorderWarningTime") {
        level_data.border_warning_time = border_warning_time;
    }
}

fn update_spawn_from_nbt(level_data: &mut LevelData, data: &NbtCompound) {
    if let Some(spawn_comp) = data.get_compound("spawn") {
        if let Some(pos) = spawn_comp.get_int_array("pos")
            && pos.len() >= 3
        {
            level_data.spawn_x = pos[0];
            level_data.spawn_y = pos[1];
            level_data.spawn_z = pos[2];
        }
        if let Some(spawn_yaw) = spawn_comp
            .get_float("yaw")
            .or_else(|| spawn_comp.get_float("SpawnAngle"))
        {
            level_data.spawn_yaw = spawn_yaw;
        }
        if let Some(spawn_pitch) = spawn_comp.get_float("pitch") {
            level_data.spawn_pitch = spawn_pitch;
        }
        // A converted world PEX saved before G7-13 has both; `spawn` is the newer.
        return;
    }
    if let Some(spawn_x) = data.get_int("SpawnX") {
        level_data.spawn_x = spawn_x;
    }
    if let Some(spawn_y) = data.get_int("SpawnY") {
        level_data.spawn_y = spawn_y;
    }
    if let Some(spawn_z) = data.get_int("SpawnZ") {
        level_data.spawn_z = spawn_z;
    }
    if let Some(spawn_yaw) = data
        .get_float("SpawnAngle")
        .or_else(|| data.get_float("SpawnYaw"))
    {
        level_data.spawn_yaw = spawn_yaw;
    }
    if let Some(spawn_pitch) = data.get_float("SpawnPitch") {
        level_data.spawn_pitch = spawn_pitch;
    }
}

fn level_data_from_nbt(data: &NbtCompound, seed: i64) -> LevelData {
    let mut level_data = LevelData::default(Seed(seed as u64));

    update_world_border_from_nbt(&mut level_data, data);
    update_spawn_from_nbt(&mut level_data, data);

    if let Some(allow_commands) = data.get_bool("allowCommands") {
        level_data.allow_commands = allow_commands;
    }
    if let Some(data_packs) = data.get_compound("DataPacks") {
        level_data.data_packs = data_packs_from_nbt(data_packs);
    }
    if let Some(features) = data.get_list("enabled_features") {
        level_data.enabled_features = strings_from_nbt(features);
    } else {
        level_data.enabled_features_missing = true;
    }
    if let Some(data_version) = data.get_int("DataVersion") {
        level_data.data_version = data_version;
    }
    if let Some(diff_comp) = data.get_compound("difficulty_settings") {
        if let Some(diff_str) = diff_comp.get_string("difficulty") {
            match diff_str {
                "peaceful" => level_data.difficulty = Difficulty::Peaceful,
                "easy" => level_data.difficulty = Difficulty::Easy,
                "normal" => level_data.difficulty = Difficulty::Normal,
                "hard" => level_data.difficulty = Difficulty::Hard,
                _ => {}
            }
        }
        if let Some(difficulty_locked) = diff_comp.get_bool("locked") {
            level_data.difficulty_locked = difficulty_locked;
        }
    } else {
        if let Some(difficulty) = data.get_byte("Difficulty").and_then(difficulty_from_id) {
            level_data.difficulty = difficulty;
        }
        if let Some(difficulty_locked) = data.get_bool("DifficultyLocked") {
            level_data.difficulty_locked = difficulty_locked;
        }
    }
    // PEX before G7-13 wrote `difficulty_settings.hardcore: false` for every world and kept a
    // converted world's old `hardcore` key beside it, so either one makes the world hardcore.
    level_data.hardcore = data.get_bool("hardcore") == Some(true)
        || data
            .get_compound("difficulty_settings")
            .and_then(|settings| settings.get_bool("hardcore"))
            == Some(true);
    if let Some(game_type) = data.get_int("GameType") {
        level_data.game_type = game_type;
    }
    if let Some(last_played) = data.get_long("LastPlayed") {
        level_data.last_played = last_played;
    }
    if let Some(level_name) = data.get_string("LevelName") {
        level_data.level_name = level_name.to_string();
    }
    if let Some(world_version) = data.get_compound("Version") {
        level_data.world_version = world_version_from_nbt(world_version);
    }
    if let Some(level_version) = data.get_int("version") {
        level_data.level_version = level_version;
    }
    if let Some(map_id) = data.get_int("map_id") {
        level_data.map_id = map_id;
    }
    if let Some(day_time) = data.get_long("DayTime") {
        level_data.day_time = day_time;
    }
    if let Some(game_time) = data.get_long("Time") {
        level_data.game_time = game_time;
    }
    if let Some(clear_weather_time) = data.get_int("clearWeatherTime") {
        level_data.clear_weather_time = clear_weather_time;
    }
    if let Some(spawn_delay) = data.get_int("WanderingTraderSpawnDelay") {
        level_data.wandering_trader_spawn_delay = spawn_delay;
    }
    if let Some(spawn_chance) = data.get_int("WanderingTraderSpawnChance") {
        level_data.wandering_trader_spawn_chance = spawn_chance;
    }

    level_data
}

fn level_data_to_nbt(info: &LevelData, data: &mut NbtCompound) {
    for key in LEGACY_LEVEL_DAT_KEYS {
        data.child_tags.remove(key);
    }
    data.put_bool("allowCommands", info.allow_commands);
    data.put_compound("DataPacks", data_packs_to_nbt(&info.data_packs));
    data.put_list("enabled_features", strings_to_nbt(&info.enabled_features));
    data.put_int("DataVersion", info.data_version);

    // 26.2 difficulty_settings
    let mut diff_comp = NbtCompound::new();
    let diff_name = match info.difficulty {
        Difficulty::Peaceful => "peaceful",
        Difficulty::Easy => "easy",
        Difficulty::Normal => "normal",
        Difficulty::Hard => "hard",
    };
    diff_comp.put_string("difficulty", diff_name.to_string());
    diff_comp.put_bool("hardcore", info.hardcore);
    diff_comp.put_bool("locked", info.difficulty_locked);
    data.put_compound("difficulty_settings", diff_comp);

    data.put_int("GameType", info.game_type);
    data.put_long("LastPlayed", info.last_played);
    data.put_long("Time", info.game_time);
    data.put_string("LevelName", info.level_name.clone());

    // 26.2 spawn
    let mut spawn_comp = NbtCompound::new();
    spawn_comp.put_string("dimension", "minecraft:overworld".to_string());
    spawn_comp.put(
        "pos",
        NbtTag::IntArray(vec![info.spawn_x, info.spawn_y, info.spawn_z]),
    );
    spawn_comp.put_float("pitch", info.spawn_pitch);
    spawn_comp.put_float("yaw", info.spawn_yaw);
    data.put_compound("spawn", spawn_comp);

    data.put_compound("Version", world_version_to_nbt(&info.world_version));
    data.put_int("version", info.level_version);
}

fn stamp_current_version(level_data: &mut LevelData) {
    level_data.data_version = MAXIMUM_SUPPORTED_WORLD_DATA_VERSION;
    level_data.level_version = MAXIMUM_SUPPORTED_LEVEL_VERSION;
    level_data.world_version = WorldVersion::default();
}

fn read_level_dat_root(path: &Path) -> Result<NbtCompound, WorldInfoError> {
    read_gzip_compound_tag(File::open(path)?)
        .map_err(|e| WorldInfoError::DeserializationError(e.to_string()))
}

fn existing_level_dat_root(path: &Path) -> Result<NbtCompound, WorldInfoError> {
    match read_level_dat_root(path) {
        Err(WorldInfoError::IoError(e)) if e.kind() == ErrorKind::NotFound => {
            Ok(NbtCompound::new())
        }
        result => result,
    }
}

/// Reads `level.dat`, or `level.dat_old` when `level.dat` is missing or can't be read, like
/// vanilla `LevelStorageAccess.getUnfixedDataTagWithFallback`.
fn read_level_dat_with_fallback(level_folder: &Path) -> Result<NbtCompound, WorldInfoError> {
    let path = level_folder.join(LEVEL_DAT_FILE_NAME);
    let old_path = level_folder.join(LEVEL_DAT_BACKUP_FILE_NAME);
    // Vanilla `LevelStorageAccess.hasWorldData`.
    if !path.exists() && !old_path.exists() {
        return Err(WorldInfoError::InfoNotFound);
    }

    let error = match read_level_dat_root(&path) {
        Ok(root) => return Ok(root),
        Err(error) => error,
    };
    warn!("Failed to load world data from {}: {error}", path.display());
    if !old_path.exists() {
        return Err(error);
    }
    info!("Attempting to use fallback {}", old_path.display());
    let root = read_level_dat_root(&old_path)?;
    restore_level_data_from_old(level_folder, &path, &old_path);
    Ok(root)
}

/// Moves `level.dat_old` back to `level.dat` and keeps a `level.dat` that failed to load as
/// `level.dat_corrupted_<time>`, like vanilla `LevelStorageAccess.restoreLevelDataFromOld`.
fn restore_level_data_from_old(level_folder: &Path, path: &Path, old_path: &Path) {
    let corrupted_path = level_folder.join(format!(
        "{LEVEL_DAT_FILE_NAME}_corrupted_{}",
        file_name_date_now()
    ));
    if let Err(e) = safe_replace_or_move_file(path, old_path, &corrupted_path, true) {
        warn!(
            "Failed to restore {} from {}: {e}",
            path.display(),
            old_path.display()
        );
    }
}

impl WorldInfoReader for AnvilLevelInfo {
    /// Loads level metadata and overlays separate settings files, including Paper overworld data.
    ///
    /// Existing root gamerule and weather files take precedence over their Paper copies.
    ///
    /// # Errors
    /// Returns an error for unreadable or malformed level metadata, unsupported versions,
    /// or a missing world seed. Optional settings readers retain their defaulting behavior.
    fn read_world_info(&self, level_folder: &Path) -> Result<LevelData, WorldInfoError> {
        let root = read_level_dat_with_fallback(level_folder)?;
        let Some(data) = root.get_compound(LEVEL_DATA_TAG) else {
            error!("The level.dat file has no {LEVEL_DATA_TAG} compound and is therefore corrupt");
            return Err(WorldInfoError::DeserializationError("Missing Data".into()));
        };

        check_data_version(data)?;
        check_level_version(data)?;

        let Some(seed) = stored_world_seed(level_folder, data) else {
            return Err(WorldInfoError::MissingWorldSeed);
        };

        let mut level_data = level_data_from_nbt(data, seed);

        if let Some(wgs) = read_world_gen_settings(level_folder) {
            level_data.world_gen_settings = wgs;
        }

        // game_rules.dat – prefer the new file; fall back to level.dat values
        if find_overworld_data_file(level_folder, "game_rules.dat").is_some() {
            level_data.game_rules = read_game_rules(level_folder);
        }

        if minecraft_data_dir(level_folder)
            .join("world_clocks.dat")
            .exists()
        {
            let clocks = read_world_clocks(level_folder);
            if let Some(overworld) = clocks.clocks.get("minecraft:overworld") {
                level_data.day_time = overworld.total_ticks;
            }
        }

        // weather.dat
        if find_overworld_data_file(level_folder, "weather.dat").is_some() {
            let weather = read_weather(level_folder);
            level_data.clear_weather_time = weather.clear_weather_time;
            level_data.rain_time = weather.rain_time;
            level_data.raining = weather.raining;
            level_data.thunder_time = weather.thunder_time;
            level_data.thundering = weather.thundering;
        }

        if find_overworld_data_file(level_folder, "wandering_trader.dat").is_some() {
            let wandering_trader = read_wandering_trader(level_folder);
            level_data.wandering_trader_spawn_delay = wandering_trader.spawn_delay;
            level_data.wandering_trader_spawn_chance = wandering_trader.spawn_chance;
        }

        Ok(level_data)
    }
}

impl WorldInfoWriter for AnvilLevelInfo {
    fn write_world_info(
        &self,
        info: &LevelData,
        level_folder: &Path,
    ) -> Result<(), WorldInfoError> {
        fs::create_dir_all(level_folder)?;

        let start = SystemTime::now();
        let since_the_epoch = start.duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut level_data = info.clone();
        level_data.last_played = since_the_epoch.as_millis() as i64;
        stamp_current_version(&mut level_data);

        // ── Write level.dat ───────────────────────────────────────────────────
        let path = level_folder.join(LEVEL_DAT_FILE_NAME);

        let _guard = LEVEL_DAT_SAVE_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut root = existing_level_dat_root(&path)?;
        let mut data_comp = root
            .get_compound(LEVEL_DATA_TAG)
            .cloned()
            .unwrap_or_default();
        level_data_to_nbt(&level_data, &mut data_comp);
        root.put_compound(LEVEL_DATA_TAG, data_comp);

        // Vanilla `LevelStorageAccess.saveLevelData`: the new file is `level<random>.dat`.
        let bytes = write_gzip_compound_tag_to_bytes(root)
            .map_err(|e| WorldInfoError::SerializationError(e.to_string()))?;
        write_and_replace(
            level_folder,
            "level",
            ".dat",
            &bytes,
            &path,
            &level_folder.join(LEVEL_DAT_BACKUP_FILE_NAME),
        )?;

        let data_version = level_data.data_version;

        // ── Write data/minecraft/*.dat files ─────────────────────────────────

        // game_rules.dat
        if let Err(e) = write_game_rules(level_folder, info, data_version) {
            error!("Failed to write game_rules.dat: {e}");
        }

        // world_gen_settings.dat
        if let Err(e) =
            write_world_gen_settings(level_folder, &info.world_gen_settings, data_version)
        {
            error!("Failed to write world_gen_settings.dat: {e}");
        }

        // world_clocks.dat – persist the overworld day_time; preserve other
        let mut clocks = read_world_clocks(level_folder);
        clocks.data_version = data_version;
        clocks
            .clocks
            .entry("minecraft:overworld".to_string())
            .and_modify(|c| c.total_ticks = info.day_time)
            .or_insert(crate::world_info::data_files::DimensionClock::at(
                info.day_time,
            ));

        if let Err(e) = write_world_clocks(level_folder, &clocks) {
            error!("Failed to write world_clocks.dat: {e}");
        }

        // weather.dat
        let weather = crate::world_info::data_files::WeatherData {
            clear_weather_time: info.clear_weather_time,
            rain_time: info.rain_time,
            raining: info.raining,
            thunder_time: info.thunder_time,
            thundering: info.thundering,
            data_version,
        };
        if let Err(e) = write_weather(level_folder, &weather) {
            error!("Failed to write weather.dat: {e}");
        }

        // wandering_trader.dat
        let mut wandering_trader = read_wandering_trader(level_folder);
        wandering_trader.spawn_delay = info.wandering_trader_spawn_delay;
        wandering_trader.spawn_chance = info.wandering_trader_spawn_chance;
        wandering_trader.data_version = data_version;
        if let Err(e) = write_wandering_trader(level_folder, &wandering_trader) {
            error!("Failed to write wandering_trader.dat: {e}");
        }

        // custom_boss_events.dat
        if let Err(e) = write_custom_boss_events_stub(level_folder, data_version) {
            error!("Failed to write custom_boss_events.dat: {e}");
        }

        // scheduled_events.dat
        if let Err(e) = write_scheduled_events_stub(level_folder, data_version) {
            error!("Failed to write scheduled_events.dat: {e}");
        }

        // random_sequences.dat
        if let Err(e) = write_random_sequences_stub(level_folder, data_version) {
            error!("Failed to write random_sequences.dat: {e}");
        }

        // scoreboard.dat

        // stopwatches.dat
        if let Err(e) = write_stopwatches_stub(level_folder, data_version) {
            error!("Failed to write stopwatches.dat: {e}");
        }

        Ok(())
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Clone)]
pub struct LevelDat {
    // This tag contains all the level data.
    #[serde(rename = "Data")]
    pub data: LevelData,
}

#[cfg(test)]
mod test {

    use pumpkin_data::game_rules::GameRuleRegistry;
    use pumpkin_nbt::{
        compound::NbtCompound,
        nbt_compress::{read_gzip_compound_tag, write_gzip_compound_tag},
        tag::NbtTag,
    };
    use pumpkin_util::{Difficulty, world_seed::Seed};
    use std::{
        fs::{self, File},
        io::ErrorKind,
        path::Path,
        sync::LazyLock,
    };
    use tempfile::TempDir;

    use crate::{
        CURRENT_MC_VERSION,
        world_info::{
            DataPacks, LevelData, MAXIMUM_SUPPORTED_LEVEL_VERSION,
            MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, MINIMUM_SUPPORTED_LEVEL_VERSION,
            MINIMUM_SUPPORTED_WORLD_DATA_VERSION, WorldGenSettings, WorldInfoError, WorldVersion,
            data_files::{
                self, minecraft_data_dir, read_world_gen_settings, write_world_gen_settings,
            },
        },
    };

    use super::{
        AnvilLevelInfo, LEGACY_LEVEL_DAT_KEYS, LEVEL_DAT_FILE_NAME, LevelDat, WorldInfoReader,
        WorldInfoWriter,
    };

    const CONVERTED_LEVEL_NAME: &str = "Converted World";

    fn converted_level_dat(seed: Option<i64>) -> NbtCompound {
        let mut world_version = NbtCompound::new();
        world_version.put_string("Name", "1.21.9".to_string());
        world_version.put_int("Id", MINIMUM_SUPPORTED_WORLD_DATA_VERSION);

        let mut data_packs = NbtCompound::new();
        data_packs.put_list("Enabled", vec![NbtTag::from("vanilla")]);

        let mut data = NbtCompound::new();
        data.put_int("DataVersion", MINIMUM_SUPPORTED_WORLD_DATA_VERSION);
        data.put_int("version", MINIMUM_SUPPORTED_LEVEL_VERSION);
        data.put_string("LevelName", CONVERTED_LEVEL_NAME.to_string());
        data.put_bool("allowCommands", true);
        data.put_byte("Difficulty", Difficulty::Hard as i8);
        data.put_int("SpawnX", 128);
        data.put_int("SpawnY", 72);
        data.put_int("SpawnZ", -64);
        data.put_float("SpawnAngle", 90.0);
        data.put_double("BorderSize", 1024.0);
        data.put_long("DayTime", 5000);
        data.put_bool("hardcore", true);
        data.put_compound("Version", world_version);
        data.put_compound("DataPacks", data_packs);
        if let Some(seed) = seed {
            let mut world_gen_settings = NbtCompound::new();
            world_gen_settings.put_long("seed", seed);
            data.put_compound("WorldGenSettings", world_gen_settings);
        }

        let mut root = NbtCompound::new();
        root.put_compound("Data", data);
        root
    }

    fn write_level_dat(level_folder: &Path, root: NbtCompound) {
        let file = File::create(level_folder.join(LEVEL_DAT_FILE_NAME)).unwrap();
        write_gzip_compound_tag(root, file).unwrap();
    }

    fn read_level_dat(level_folder: &Path) -> NbtCompound {
        let file = File::open(level_folder.join(LEVEL_DAT_FILE_NAME)).unwrap();
        read_gzip_compound_tag(file).unwrap()
    }

    /// Builds a disposable world with non-default Paper settings and no competing root copies.
    ///
    /// Constructs the imported NBT independently of the settings writers under test.
    /// Propagates temporary-directory, world-writing, and fixture I/O errors.
    fn paper_settings_fixture() -> Result<TempDir, Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        AnvilLevelInfo.write_world_info(&LevelData::default(Seed(3367)), directory.path())?;
        let paper_data = directory
            .path()
            .join("dimensions/minecraft/overworld/data/minecraft");
        fs::create_dir_all(&paper_data)?;

        let mut rules = NbtCompound::new();
        rules.put_bool("minecraft:keep_inventory", true);
        rules.put_int("minecraft:random_tick_speed", 19);
        let mut weather = NbtCompound::new();
        weather.put_int("clear_weather_time", 4321);
        weather.put_int("rain_time", 5001);
        weather.put_int("thunder_time", 6001);
        weather.put_bool("raining", true);
        weather.put_bool("thundering", true);
        let mut trader = NbtCompound::new();
        trader.put_int("spawn_delay", 1234);
        trader.put_int("spawn_chance", 65);

        for (name, data) in [
            ("game_rules.dat", rules),
            ("weather.dat", weather),
            ("wandering_trader.dat", trader),
        ] {
            let mut root = NbtCompound::new();
            root.put_int("DataVersion", MAXIMUM_SUPPORTED_WORLD_DATA_VERSION);
            root.put_compound("data", data);
            write_gzip_compound_tag(root, File::create(paper_data.join(name))?)?;
            fs::remove_file(minecraft_data_dir(directory.path()).join(name))?;
        }
        Ok(directory)
    }

    /// Checks that imported settings survive a save and reload without altering Paper's files.
    #[test]
    fn paper_overworld_settings_survive_load_and_save() -> Result<(), Box<dyn std::error::Error>> {
        let directory = paper_settings_fixture()?;
        let paper_data = directory
            .path()
            .join("dimensions/minecraft/overworld/data/minecraft");
        let mut originals = Vec::new();
        for name in ["game_rules.dat", "weather.dat", "wandering_trader.dat"] {
            let path = paper_data.join(name);
            originals.push((path.clone(), fs::read(path)?));
        }

        let loaded = AnvilLevelInfo.read_world_info(directory.path())?;
        assert!(loaded.game_rules.keep_inventory);
        assert_eq!(loaded.game_rules.random_tick_speed, 19);
        assert_eq!(loaded.clear_weather_time, 4321);
        let weather = data_files::read_weather(directory.path());
        assert_eq!((weather.rain_time, weather.thunder_time), (5001, 6001));
        assert!(weather.raining && weather.thundering);
        let trader = data_files::read_wandering_trader(directory.path());
        assert_eq!((trader.spawn_delay, trader.spawn_chance), (1234, 65));

        AnvilLevelInfo.write_world_info(&loaded, directory.path())?;
        let reloaded = AnvilLevelInfo.read_world_info(directory.path())?;
        assert_eq!(reloaded.game_rules, loaded.game_rules);
        assert_eq!(reloaded.clear_weather_time, 4321);
        assert_eq!(data_files::read_weather(directory.path()), weather);
        assert_eq!(data_files::read_wandering_trader(directory.path()), trader);
        for (path, original) in originals {
            assert_eq!(fs::read(path)?, original);
        }
        Ok(())
    }

    /// Checks that conflicting root settings remain authoritative across repeated saves.
    #[test]
    fn root_settings_take_precedence_over_paper() -> Result<(), Box<dyn std::error::Error>> {
        let directory = paper_settings_fixture()?;
        let rules = GameRuleRegistry {
            keep_inventory: false,
            random_tick_speed: 7,
            ..GameRuleRegistry::default()
        };
        let weather = data_files::WeatherData {
            clear_weather_time: 27,
            rain_time: 28,
            ..data_files::WeatherData::default()
        };
        let trader = data_files::WanderingTraderData {
            spawn_delay: 73,
            spawn_chance: 35,
            ..data_files::WanderingTraderData::default()
        };
        let mut level = LevelData::default(Seed(0));
        level.game_rules = rules.clone();
        data_files::write_game_rules(
            directory.path(),
            &level,
            MAXIMUM_SUPPORTED_WORLD_DATA_VERSION,
        )?;
        data_files::write_weather(directory.path(), &weather)?;
        data_files::write_wandering_trader(directory.path(), &trader)?;

        for _ in 0..2 {
            let loaded = AnvilLevelInfo.read_world_info(directory.path())?;
            assert_eq!(loaded.game_rules, rules);
            assert_eq!(loaded.clear_weather_time, 27);
            let actual_weather = data_files::read_weather(directory.path());
            assert_eq!(actual_weather.rain_time, 28);
            assert!(!actual_weather.raining && !actual_weather.thundering);
            let actual_trader = data_files::read_wandering_trader(directory.path());
            assert_eq!(
                (actual_trader.spawn_delay, actual_trader.spawn_chance),
                (73, 35)
            );
            AnvilLevelInfo.write_world_info(&loaded, directory.path())?;
        }
        Ok(())
    }

    /// Checks that saving preserves imported scheduled events without creating a root stub.
    #[test]
    fn paper_scheduled_events_are_not_shadowed_on_save() -> Result<(), Box<dyn std::error::Error>> {
        let directory = paper_settings_fixture()?;
        let path = directory
            .path()
            .join("dimensions/minecraft/overworld/data/minecraft/scheduled_events.dat");
        let mut data = NbtCompound::new();
        data.put_list("events", Vec::new());
        let mut root = NbtCompound::new();
        root.put_int("DataVersion", MAXIMUM_SUPPORTED_WORLD_DATA_VERSION);
        root.put_compound("data", data);
        write_gzip_compound_tag(root, File::create(&path)?)?;
        let original = fs::read(&path)?;
        let root_path = minecraft_data_dir(directory.path()).join("scheduled_events.dat");
        fs::remove_file(&root_path)?;

        let loaded = AnvilLevelInfo.read_world_info(directory.path())?;
        AnvilLevelInfo.write_world_info(&loaded, directory.path())?;
        assert!(!root_path.exists());
        assert_eq!(fs::read(path)?, original);
        Ok(())
    }

    #[test]
    fn preserve_level_dat_seed() {
        let seed = 1337;

        let data = LevelData::default(Seed(1337));

        let temp_dir = TempDir::new().unwrap();

        AnvilLevelInfo
            .write_world_info(&data, temp_dir.path())
            .unwrap();

        let data = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();

        assert_eq!(data.world_gen_settings.seed, seed);
    }

    #[test]
    fn creates_missing_world_directory_when_writing() {
        let temp_dir = TempDir::new().unwrap();
        let level_folder = temp_dir.path().join("world");

        AnvilLevelInfo
            .write_world_info(&LevelData::default(Seed(42)), &level_folder)
            .unwrap();

        let level_files: Vec<_> = fs::read_dir(&level_folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with("level"))
            .collect();
        assert_eq!(level_files, [LEVEL_DAT_FILE_NAME]);
    }

    #[test]
    fn reports_missing_level_dat_as_info_not_found() {
        let temp_dir = TempDir::new().unwrap();

        let error = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap_err();

        assert!(matches!(error, WorldInfoError::InfoNotFound));
    }

    #[test]
    fn reports_writer_io_errors_as_io_errors() {
        let temp_dir = TempDir::new().unwrap();
        let level_folder = temp_dir.path().join("world");
        File::create(&level_folder).unwrap();

        let error = AnvilLevelInfo
            .write_world_info(&LevelData::default(Seed(42)), &level_folder)
            .unwrap_err();

        let WorldInfoError::IoError(error) = error else {
            panic!("expected writer I/O error");
        };
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    }

    #[test]
    fn read_level_dat_without_series() {
        let temp_dir = TempDir::new().unwrap();
        write_level_dat(temp_dir.path(), converted_level_dat(Some(987_654_321)));

        let data = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();

        assert_eq!(data.world_gen_settings.seed, 987_654_321);
        assert_eq!((data.spawn_x, data.spawn_y, data.spawn_z), (128, 72, -64));
        assert_eq!(data.spawn_yaw, 90.0);
        assert_eq!(data.level_name, CONVERTED_LEVEL_NAME);
        assert_eq!(data.difficulty, Difficulty::Hard);
        assert!(data.allow_commands);
        assert_eq!(data.border_size, 1024.0);
        assert_eq!(data.border_safe_zone, 5.0);
        assert_eq!(data.day_time, 5000);
        assert_eq!(data.data_version, MINIMUM_SUPPORTED_WORLD_DATA_VERSION);
        assert_eq!(data.level_version, MINIMUM_SUPPORTED_LEVEL_VERSION);
        assert_eq!(data.world_version.name, "1.21.9");
        assert_eq!(data.world_version.id, MINIMUM_SUPPORTED_WORLD_DATA_VERSION);
        assert_eq!(data.world_version.series, "main");
        assert!(!data.world_version.snapshot);
        assert_eq!(data.data_packs.enabled, vec!["vanilla".to_string()]);
        assert!(data.data_packs.disabled.is_empty());
    }

    #[test]
    fn reject_level_dat_without_seed() {
        let temp_dir = TempDir::new().unwrap();
        write_level_dat(temp_dir.path(), converted_level_dat(None));

        let error = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap_err();

        assert!(matches!(error, WorldInfoError::MissingWorldSeed));
    }

    #[test]
    fn read_26_x_world_gen_settings_layout() {
        let temp_dir = TempDir::new().unwrap();
        write_level_dat(temp_dir.path(), converted_level_dat(None));

        let data_dir = temp_dir
            .path()
            .join("dimensions")
            .join("minecraft")
            .join("overworld")
            .join("data")
            .join("minecraft");
        fs::create_dir_all(&data_dir).unwrap();

        let mut settings = NbtCompound::new();
        settings.put_long("seed", -2_016_744_919_588_476_706);
        let mut data = NbtCompound::new();
        data.put_compound("data", settings);
        let mut root = NbtCompound::new();
        root.put_compound("Data", data);

        write_gzip_compound_tag(
            root,
            File::create(data_dir.join("world_gen_settings.dat")).unwrap(),
        )
        .unwrap();

        let level_data = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();

        assert_eq!(
            level_data.world_gen_settings.seed,
            -2_016_744_919_588_476_706
        );
    }

    #[test]
    fn rewrite_level_dat_keeps_unmanaged_tags() {
        let temp_dir = TempDir::new().unwrap();
        write_level_dat(temp_dir.path(), converted_level_dat(Some(42)));

        let mut level_data = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        level_data.level_name = "Renamed World".to_string();
        AnvilLevelInfo
            .write_world_info(&level_data, temp_dir.path())
            .unwrap();

        let root = read_level_dat(temp_dir.path());
        let data = root.get_compound("Data").unwrap();
        assert_eq!(data.get_bool("hardcore"), Some(true));
        assert_eq!(
            data.get_compound("difficulty_settings")
                .and_then(|settings| settings.get_bool("hardcore")),
            Some(true)
        );
        assert_eq!(
            data.get_compound("spawn")
                .and_then(|spawn| spawn.get_int_array("pos")),
            Some([128, 72, -64].as_slice())
        );
        for key in LEGACY_LEVEL_DAT_KEYS {
            assert!(!data.has(key), "{key}");
        }
        assert_eq!(data.get_string("LevelName"), Some("Renamed World"));
        assert_eq!(
            data.get_compound("Version").unwrap().get_string("Series"),
            Some("main")
        );
    }

    #[test]
    fn rewrite_level_dat_stamps_current_version() {
        let temp_dir = TempDir::new().unwrap();
        write_level_dat(temp_dir.path(), converted_level_dat(Some(42)));

        let imported = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        AnvilLevelInfo
            .write_world_info(&imported, temp_dir.path())
            .unwrap();

        let root = read_level_dat(temp_dir.path());
        let data = root.get_compound("Data").unwrap();
        assert_eq!(
            data.get_int("DataVersion"),
            Some(MAXIMUM_SUPPORTED_WORLD_DATA_VERSION)
        );
        assert_eq!(
            data.get_int("version"),
            Some(MAXIMUM_SUPPORTED_LEVEL_VERSION)
        );

        let version = data.get_compound("Version").unwrap();
        assert_eq!(version.get_string("Name"), Some(CURRENT_MC_VERSION));
        assert_eq!(
            version.get_int("Id"),
            Some(MAXIMUM_SUPPORTED_WORLD_DATA_VERSION)
        );

        let game_rules_path = minecraft_data_dir(temp_dir.path()).join("game_rules.dat");
        let game_rules = read_gzip_compound_tag(File::open(game_rules_path).unwrap()).unwrap();
        assert_eq!(
            game_rules.get_int("DataVersion"),
            Some(MAXIMUM_SUPPORTED_WORLD_DATA_VERSION)
        );
    }

    /// Vanilla 26.3 failed to parse PEX's `game_rules.dat` and `world_clocks.dat` (found by the
    /// world round trip): `DataVersion` belongs beside `data`, not in it.
    #[test]
    fn saved_data_files_keep_data_version_beside_data_like_vanilla() {
        let temp_dir = TempDir::new().unwrap();
        AnvilLevelInfo
            .write_world_info(&LevelData::default(Seed(11)), temp_dir.path())
            .unwrap();

        for name in [
            "game_rules.dat",
            "world_clocks.dat",
            "world_gen_settings.dat",
        ] {
            let path = minecraft_data_dir(temp_dir.path()).join(name);
            let root = read_gzip_compound_tag(File::open(path).unwrap()).unwrap();
            assert_eq!(
                root.get_int("DataVersion"),
                Some(MAXIMUM_SUPPORTED_WORLD_DATA_VERSION),
                "{name}"
            );
            let data = root.get_compound("data").unwrap();
            assert_eq!(data.get_int("DataVersion"), None, "{name}");
        }

        let read = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        assert_eq!(read.world_gen_settings.seed, 11);
    }

    /// G7-13: vanilla 26.3 keeps the seed only in `world_gen_settings.dat`.
    #[test]
    fn a_save_moves_the_seed_and_border_out_of_level_dat() {
        let temp_dir = TempDir::new().unwrap();
        write_level_dat(temp_dir.path(), converted_level_dat(Some(8_675_309)));

        let imported = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        assert!(imported.legacy_border);
        AnvilLevelInfo
            .write_world_info(&imported, temp_dir.path())
            .unwrap();

        let root = read_level_dat(temp_dir.path());
        assert!(!root.get_compound("Data").unwrap().has("WorldGenSettings"));
        assert_eq!(
            read_world_gen_settings(temp_dir.path()).map(|settings| settings.seed),
            Some(8_675_309)
        );
        let reloaded = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        assert_eq!(reloaded.world_gen_settings.seed, 8_675_309);
        assert!(!reloaded.legacy_border);
        assert!(reloaded.hardcore);
    }

    #[test]
    fn world_gen_settings_keep_structures_and_bonus_chest_as_read() {
        let temp_dir = TempDir::new().unwrap();
        let mut level_data = LevelData::default(Seed(5));
        level_data.world_gen_settings.generate_structures = false;
        level_data.world_gen_settings.bonus_chest = true;
        AnvilLevelInfo
            .write_world_info(&level_data, temp_dir.path())
            .unwrap();

        let data = read_data_file(temp_dir.path(), "world_gen_settings.dat").unwrap();
        assert_eq!(data.get_bool("generate_structures"), Some(false));
        assert_eq!(data.get_bool("bonus_chest"), Some(true));
        let reloaded = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        assert!(!reloaded.world_gen_settings.generate_structures);
        assert!(reloaded.world_gen_settings.bonus_chest);
    }

    #[test]
    fn world_clocks_keep_every_clock_state_field() {
        let temp_dir = TempDir::new().unwrap();
        let mut end = NbtCompound::new();
        end.put_long("total_ticks", 900);
        end.put_float("partial_tick", 0.5);
        end.put_float("rate", 2.0);
        end.put_bool("paused", true);
        let mut overworld = NbtCompound::new();
        overworld.put_long("total_ticks", 10);
        overworld.put_bool("paused", true);
        let mut clocks = NbtCompound::new();
        clocks.put_compound("minecraft:the_end", end.clone());
        clocks.put_compound("minecraft:overworld", overworld);
        write_data_file(
            temp_dir.path(),
            "world_clocks.dat",
            MAXIMUM_SUPPORTED_WORLD_DATA_VERSION,
            clocks,
        )
        .unwrap();

        let mut level_data = LevelData::default(Seed(3));
        level_data.day_time = 20;
        AnvilLevelInfo
            .write_world_info(&level_data, temp_dir.path())
            .unwrap();

        let saved = read_data_file(temp_dir.path(), "world_clocks.dat").unwrap();
        assert_eq!(saved.get_compound("minecraft:the_end"), Some(&end));
        let overworld = saved.get_compound("minecraft:overworld").unwrap();
        assert_eq!(overworld.get_long("total_ticks"), Some(20));
        assert_eq!(overworld.get_bool("paused"), Some(true));
        // Left out at their defaults, like vanilla.
        assert!(!overworld.has("partial_tick") && !overworld.has("rate"));
    }

    #[test]
    fn round_trip_level_dat() {
        let temp_dir = TempDir::new().unwrap();

        let mut original = LevelData::default(Seed(4242));
        original.level_name = "Round Trip".to_string();
        original.difficulty = Difficulty::Easy;
        original.difficulty_locked = true;
        original.set_pos(16, -32);
        original.spawn_y = 64;
        original.spawn_yaw = 45.0;
        original.hardcore = true;
        original.game_type = 2;
        original.day_time = 12_345;
        original.map_id = 3;
        original
            .enabled_features
            .push("minecraft:minecart_improvements".to_string());

        AnvilLevelInfo
            .write_world_info(&original, temp_dir.path())
            .unwrap();

        let root = read_level_dat(temp_dir.path());
        let data = root.get_compound("Data").unwrap();
        assert_eq!(
            data.get_int("DataVersion"),
            Some(MAXIMUM_SUPPORTED_WORLD_DATA_VERSION)
        );
        assert_eq!(
            data.get_int("version"),
            Some(MAXIMUM_SUPPORTED_LEVEL_VERSION)
        );
        assert_eq!(data.get_string("LevelName"), Some("Round Trip"));
        let difficulty = data.get_compound("difficulty_settings").unwrap();
        assert_eq!(difficulty.get_string("difficulty"), Some("easy"));
        assert_eq!(difficulty.get_bool("locked"), Some(true));
        assert_eq!(difficulty.get_bool("hardcore"), Some(true));
        assert_eq!(data.get_int("GameType"), Some(2));
        assert_eq!(data.get_bool("allowCommands"), Some(true));
        let spawn = data.get_compound("spawn").unwrap();
        assert_eq!(spawn.get_int_array("pos"), Some([16, 64, -32].as_slice()));
        assert_eq!(spawn.get_float("yaw"), Some(45.0));
        for key in LEGACY_LEVEL_DAT_KEYS {
            assert!(!data.has(key), "{key}");
        }
        assert!(data.get_long("LastPlayed").is_some_and(|played| played > 0));

        let version = data.get_compound("Version").unwrap();
        assert_eq!(version.get_string("Name"), Some(CURRENT_MC_VERSION));
        assert_eq!(
            version.get_int("Id"),
            Some(MAXIMUM_SUPPORTED_WORLD_DATA_VERSION)
        );
        assert_eq!(version.get_bool("Snapshot"), Some(false));
        assert_eq!(version.get_string("Series"), Some("main"));

        let data_packs = data.get_compound("DataPacks").unwrap();
        assert_eq!(
            data_packs.get_list("Enabled"),
            Some([NbtTag::from("vanilla")].as_slice())
        );
        assert!(
            data_packs
                .get_list("Disabled")
                .is_some_and(<[NbtTag]>::is_empty)
        );

        let mut reloaded = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        assert!(reloaded.last_played > 0);
        reloaded.last_played = original.last_played;

        assert_eq!(reloaded, original);
    }

    static LEVEL_DAT: LazyLock<LevelDat> = LazyLock::new(|| LevelDat {
        data: LevelData {
            allow_commands: true,
            border_center_x: 0.0,
            border_center_z: 0.0,
            border_damage_per_block: 0.2,
            border_size: 59_999_968.0,
            border_safe_zone: 5.0,
            border_size_lerp_target: 59_999_968.0,
            border_size_lerp_time: 0,
            border_warning_blocks: 5.0,
            border_warning_time: 15.0,
            clear_weather_time: 0,
            wandering_trader_spawn_delay: 24_000,
            wandering_trader_spawn_chance: 25,
            data_packs: DataPacks {
                disabled: vec![
                    "minecart_improvements".to_string(),
                    "redstone_experiments".to_string(),
                    "trade_rebalance".to_string(),
                ],
                enabled: vec!["vanilla".to_string()],
            },
            enabled_features: vec!["minecraft:vanilla".to_string()],
            enabled_features_missing: false,
            data_version: 4189,
            day_time: 1727,
            game_time: 1727,
            rain_time: 0,
            raining: false,
            thunder_time: 0,
            thundering: false,
            difficulty: Difficulty::Normal,
            difficulty_locked: false,
            hardcore: false,
            game_type: 0,
            game_rules: GameRuleRegistry {
                block_explosion_drop_decay: true,
                command_block_output: true,
                drowning_damage: true,
                ender_pearls_vanish_on_death: true,
                fall_damage: true,
                fire_damage: true,
                forgive_dead_players: true,
                freeze_damage: true,
                global_sound_events: true,
                keep_inventory: false,
                lava_source_conversion: false,
                log_admin_commands: true,
                max_entity_cramming: 24,
                mob_explosion_drop_decay: true,
                mob_griefing: true,
                players_nether_portal_creative_delay: 0,
                players_nether_portal_default_delay: 80,
                players_sleeping_percentage: 100,
                projectiles_can_break_blocks: true,
                random_tick_speed: 3,
                reduced_debug_info: false,
                send_command_feedback: true,
                show_death_messages: true,
                spectators_generate_chunks: true,
                tnt_explosion_drop_decay: false,
                universal_anger: false,
                water_source_conversion: true,
                ..Default::default()
            },
            world_gen_settings: WorldGenSettings::new(Seed(1)),
            last_played: 1733847709327,
            level_name: "New World".to_string(),
            spawn_x: 160,
            spawn_y: 70,
            spawn_z: 160,
            spawn_yaw: 0.0,
            spawn_pitch: 0.0,
            level_version: 19133,
            world_version: WorldVersion {
                name: "1.21.4".to_string(),
                id: 4189,
                snapshot: false,
                series: "main".to_string(),
            },
            map_id: 0,
            legacy_border: false,
        },
    });

    // #[test]
    // fn deserialize_level_dat() {
    //     let raw_compressed_nbt = fs::read("assets/level_1_21_4.dat").unwrap();
    //     assert!(!raw_compressed_nbt.is_empty());

    //     let mut decoder = GzDecoder::new(&raw_compressed_nbt[..]);
    //     let mut buf = Vec::new();
    //     decoder.read_to_end(&mut buf).unwrap();
    //     let level_dat: LevelDat = from_bytes(Cursor::new(buf)).expect("Failed to decode from file");

    //     assert_eq!(level_dat, *LEVEL_DAT);
    // }

    #[test]
    fn serialize_level_dat() {
        let mut data_comp = pumpkin_nbt::compound::NbtCompound::new();
        data_comp.put_int("DataVersion", LEVEL_DAT.data.data_version);
        data_comp.put_long("LastPlayed", LEVEL_DAT.data.last_played);

        let mut root = pumpkin_nbt::compound::NbtCompound::new();
        root.put_compound("Data", data_comp);

        let bytes = pumpkin_nbt::Nbt::from(root).write();
        assert!(!bytes.is_empty());
    }

    #[test]
    fn spawn_and_difficulty_format_26_3() {
        let temp_dir = TempDir::new().unwrap();

        let mut data_comp = NbtCompound::new();
        data_comp.put_int("DataVersion", 5023);
        data_comp.put_int("version", 19133);
        data_comp.put_string("LevelName", "26.2 Test".to_string());
        data_comp.put_long("LastPlayed", 123456789);
        data_comp.put_long("DayTime", 1000);

        // 26.2 difficulty_settings compound
        let mut diff_comp = NbtCompound::new();
        diff_comp.put_string("difficulty", "hard".to_string());
        diff_comp.put_bool("locked", true);
        diff_comp.put_bool("hardcore", false);
        data_comp.put_compound("difficulty_settings", diff_comp);

        // 26.2 spawn compound
        let mut spawn_comp = NbtCompound::new();
        spawn_comp.put_string("dimension", "minecraft:overworld".to_string());
        spawn_comp.put("pos", NbtTag::IntArray(vec![42, -60, 99]));
        spawn_comp.put_float("pitch", 15.0);
        spawn_comp.put_float("yaw", 180.0);
        data_comp.put_compound("spawn", spawn_comp);

        let mut root = NbtCompound::new();
        root.put_compound("Data", data_comp);
        write_level_dat(temp_dir.path(), root);

        // Write world_gen_settings.dat
        let mut wgs = WorldGenSettings::new(Seed(777));
        wgs.dimensions.insert(
            "minecraft:overworld".to_string(),
            crate::world_info::Dimension {
                generator: crate::world_info::Generator {
                    settings: Some(crate::world_info::GeneratorSettings::Compound(
                        serde_json::json!({
                            "biome": "minecraft:the_void",
                            "layers": [
                                { "block": "minecraft:air", "height": 1 }
                            ]
                        }),
                    )),
                    biome_source: None,
                    generator_type: "minecraft:flat".to_string(),
                },
                dimension_type: "minecraft:overworld".to_string(),
            },
        );
        write_world_gen_settings(temp_dir.path(), &wgs, 5023).unwrap();

        let loaded = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();
        assert_eq!(loaded.spawn_x, 42);
        assert_eq!(loaded.spawn_y, -60);
        assert_eq!(loaded.spawn_z, 99);
        assert_eq!(loaded.spawn_pitch, 15.0);
        assert_eq!(loaded.spawn_yaw, 180.0);
        assert_eq!(loaded.difficulty, Difficulty::Hard);
        assert!(loaded.difficulty_locked);

        let read_wgs = read_world_gen_settings(temp_dir.path()).unwrap();
        assert_eq!(read_wgs.seed, 777);
        let overworld_dim = read_wgs.dimensions.get("minecraft:overworld").unwrap();
        assert_eq!(overworld_dim.generator.generator_type, "minecraft:flat");
        if let Some(crate::world_info::GeneratorSettings::Compound(val)) =
            &overworld_dim.generator.settings
        {
            assert_eq!(val["biome"], "minecraft:the_void");
        } else {
            panic!("Expected Compound generator settings");
        }
    }

    #[test]
    fn time_and_weather_survive_a_save() {
        let temp_dir = TempDir::new().unwrap();
        let mut level_data = LEVEL_DAT.data.clone();
        level_data.world_gen_settings = WorldGenSettings::new(Seed(9999));
        level_data.game_time = 987_654;
        level_data.day_time = 18_000;
        level_data.clear_weather_time = 0;
        level_data.raining = true;
        level_data.rain_time = 1200;
        level_data.thundering = true;
        level_data.thunder_time = 600;

        AnvilLevelInfo
            .write_world_info(&level_data, temp_dir.path())
            .unwrap();
        let root = read_level_dat(temp_dir.path());
        assert_eq!(
            root.get_compound("Data").unwrap().get_long("Time"),
            Some(987_654)
        );
        let loaded = AnvilLevelInfo.read_world_info(temp_dir.path()).unwrap();

        assert_eq!((loaded.game_time, loaded.day_time), (987_654, 18_000));
        assert!(loaded.raining && loaded.thundering);
        assert_eq!((loaded.rain_time, loaded.thunder_time), (1200, 600));
    }

    #[test]
    fn all_26_3_minecraft_data_files_written_and_read() {
        let temp_dir = TempDir::new().unwrap();
        let mut level_data = LEVEL_DAT.data.clone();
        level_data.data_version = 5023;
        level_data.day_time = 24000;
        level_data.clear_weather_time = 100;
        level_data.world_gen_settings = WorldGenSettings::new(Seed(9999));

        AnvilLevelInfo
            .write_world_info(&level_data, temp_dir.path())
            .unwrap();

        let data_dir = temp_dir.path().join("data").join("minecraft");
        let expected_files = [
            "game_rules.dat",
            "random_sequences.dat",
            "stopwatches.dat",
            "wandering_trader.dat",
            "world_clocks.dat",
            "world_gen_settings.dat",
            "scheduled_events.dat",
            "custom_boss_events.dat",
            "weather.dat",
        ];

        for file_name in &expected_files {
            let file_path = data_dir.join(file_name);
            assert!(
                file_path.exists(),
                "Expected file {file_name} to exist in data/minecraft/"
            );
        }

        // Verify world_gen_settings.dat read
        let loaded_wgs =
            crate::world_info::data_files::read_world_gen_settings(temp_dir.path()).unwrap();
        assert_eq!(loaded_wgs.seed, 9999);

        // Verify weather.dat read
        let loaded_weather = crate::world_info::data_files::read_weather(temp_dir.path());
        assert_eq!(loaded_weather.clear_weather_time, 100);

        // Verify world_clocks.dat read
        let loaded_clocks = crate::world_info::data_files::read_world_clocks(temp_dir.path());
        assert_eq!(
            loaded_clocks
                .clocks
                .get("minecraft:overworld")
                .unwrap()
                .total_ticks,
            24000
        );

        // Verify wandering_trader.dat read
        let loaded_wt = crate::world_info::data_files::read_wandering_trader(temp_dir.path());
        assert_eq!(loaded_wt.spawn_delay, 24000);
        assert_eq!(loaded_wt.spawn_chance, 25);
    }
}
