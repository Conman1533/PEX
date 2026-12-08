use crate::entity::player::{DATA_VERSION, Player};
use crate::world::World;
use dashmap::{DashMap, DashSet};
use pumpkin_data::dimension::Dimension;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
use pumpkin_world::world_info::data_files::{read_data_file, write_data_file};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, warn};

/// Vanilla's `MapIndex`, `data/minecraft/maps/last_id.dat`.
const LAST_ID: &str = "maps/last_id.dat";
const MAP_SIZE: usize = 128 * 128;

/// The saved-data name of map `id`, vanilla's `MapId.key()`.
fn map_file(id: i32) -> String {
    format!("maps/{id}.dat")
}

/// The server's maps, loaded from and saved to `data/minecraft/maps/` like vanilla's saved data.
pub struct MapManager {
    pub maps: DashMap<i32, Arc<Mutex<MapData>>>,
    /// Ids looked up that have no file, so a held map without data doesn't read the disk each tick.
    missing: DashSet<i32>,
    folder: PathBuf,
    /// The last id handed out, vanilla's `MapIndex.lastMapId` (-1 before the first map).
    last_id: AtomicI32,
}

impl MapManager {
    /// Opens the maps of the world in `folder`. `legacy_next_id` is the next map id an older PEX
    /// kept in `level.dat`, used when the world has no `last_id.dat` yet.
    #[must_use]
    pub fn new(folder: PathBuf, legacy_next_id: i32) -> Self {
        let last_id = read_data_file(&folder, LAST_ID)
            .map_or(legacy_next_id - 1, |data| data.get_int("map").unwrap_or(-1));
        Self {
            maps: DashMap::new(),
            missing: DashSet::new(),
            folder,
            last_id: AtomicI32::new(last_id),
        }
    }

    /// Hands out a new map id, vanilla's `MapIndex.getNextMapId`.
    pub fn next_id(&self) -> i32 {
        self.last_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The map with this id, read from its file the first time it is asked for.
    #[must_use]
    pub fn get_map(&self, id: i32) -> Option<Arc<Mutex<MapData>>> {
        if let Some(map) = self.maps.get(&id) {
            return Some(map.clone());
        }
        if self.missing.contains(&id) {
            return None;
        }
        let Some(map) = read_data_file(&self.folder, &map_file(id)).and_then(MapData::from_nbt)
        else {
            self.missing.insert(id);
            return None;
        };
        Some(
            self.maps
                .entry(id)
                .or_insert_with(|| Arc::new(Mutex::new(map)))
                .clone(),
        )
    }

    /// Writes every map changed since the last save, and `last_id.dat`.
    pub fn save(&self) {
        if let Err(err) = std::fs::create_dir_all(self.folder.join("data/minecraft/maps")) {
            error!("Failed to create the maps folder: {err}");
            return;
        }
        for entry in &self.maps {
            let mut map = entry
                .value()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !map.unsaved {
                continue;
            }
            match write_data_file(
                &self.folder,
                &map_file(*entry.key()),
                DATA_VERSION,
                map.to_nbt(),
            ) {
                Ok(()) => map.unsaved = false,
                Err(err) => error!("Failed to save map {}: {err}", entry.key()),
            }
        }
        let last_id = self.last_id.load(Ordering::SeqCst);
        let mut index = NbtCompound::new();
        // `optionalFieldOf("map", -1)` leaves out the default.
        if last_id != -1 {
            index.put_int("map", last_id);
        }
        if let Err(err) = write_data_file(&self.folder, LAST_ID, DATA_VERSION, index) {
            error!("Failed to save {LAST_ID}: {err}");
        }
    }

    #[must_use]
    pub fn create_map(
        &self,
        id: i32,
        dimension: Dimension,
        x: i32,
        z: i32,
        scale: i8,
    ) -> Arc<Mutex<MapData>> {
        let map = Arc::new(Mutex::new(MapData::new(dimension, x, z, scale)));
        self.maps.insert(id, map.clone());
        self.missing.remove(&id);
        map
    }
}

pub struct MapData {
    pub scale: i8,
    pub locked: bool,
    pub dimension: Dimension,
    pub center_x: i32,
    pub center_z: i32,
    pub colors: Box<[u8; 128 * 128]>,
    pub decorations: Vec<MapDecoration>,
    pub dirty: bool,
    pub fully_updated: bool,
    /// Changed since it was last written to disk.
    pub unsaved: bool,
    /// Saved keys PEX doesn't model (`trackingPosition`, `unlimitedTracking`, `banners`,
    /// `frames`), written back as read.
    pub extra: NbtCompound,
}

impl MapData {
    #[must_use]
    pub fn new(dimension: Dimension, x: i32, z: i32, scale: i8) -> Self {
        Self {
            scale,
            locked: false,
            dimension,
            center_x: x,
            center_z: z,
            colors: Box::new([0; 128 * 128]),
            decorations: Vec::new(),
            dirty: true,
            fully_updated: false,
            unsaved: true,
            extra: NbtCompound::new(),
        }
    }

    /// Reads vanilla's map saved data (`MapItemSavedData.CODEC`).
    #[must_use]
    pub fn from_nbt(mut data: NbtCompound) -> Option<Self> {
        let dimension_name = data.get_string("dimension")?;
        let Some(dimension) = Dimension::from_name(dimension_name) else {
            warn!("Skipping a map in unknown dimension {dimension_name}");
            return None;
        };
        let mut map = Self::new(
            dimension.clone(),
            data.get_int("xCenter")?,
            data.get_int("zCenter")?,
            data.get_byte("scale").unwrap_or(0),
        );
        // Vanilla keeps the blank map when `colors` has the wrong length.
        if let Some(colors) = data.get_byte_array("colors")
            && colors.len() == MAP_SIZE
        {
            for (to, from) in map.colors.iter_mut().zip(colors) {
                *to = *from as u8;
            }
        }
        map.locked = data.get_bool("locked").unwrap_or(false);
        map.unsaved = false;
        // The saved picture is the map so far: only the area around a holder is drawn again.
        map.fully_updated = true;
        for key in [
            "dimension",
            "xCenter",
            "zCenter",
            "scale",
            "colors",
            "locked",
        ] {
            data.child_tags.remove(key);
        }
        map.extra = data;
        Some(map)
    }

    /// Vanilla's map saved data, leaving out fields at their defaults like its codec.
    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut data = self.extra.clone();
        data.put_string("dimension", self.dimension.minecraft_name.to_string());
        data.put_int("xCenter", self.center_x);
        data.put_int("zCenter", self.center_z);
        if self.scale != 0 {
            data.put_byte("scale", self.scale);
        }
        let colors: Box<[i8]> = self.colors.iter().map(|&color| color as i8).collect();
        data.put("colors", NbtTag::ByteArray(colors));
        if self.locked {
            data.put_bool("locked", true);
        }
        data
    }

    pub fn set_color(&mut self, x: usize, z: usize, color: u8) {
        if x < 128 && z < 128 {
            let idx = z * 128 + x;
            if self.colors[idx] != color {
                self.colors[idx] = color;
                self.dirty = true;
                self.unsaved = true;
            }
        }
    }

    /// Whether a holder in `dimension` draws on this map: vanilla `MapItem.inventoryTick` skips
    /// a locked map, and `MapItem.update` a map of another dimension.
    #[must_use]
    pub fn updates_in(&self, dimension: &Dimension) -> bool {
        !self.locked && self.dimension.minecraft_name == dimension.minecraft_name
    }

    pub fn update(&mut self, player: &Player) {
        let world = player.world();
        self.update_from(&world, player.position());
    }

    /// Vanilla `MapItem.update`: draws the area around a holder at `player_pos` in `world`.
    pub fn update_from(&mut self, world: &World, player_pos: Vector3<f64>) {
        if !self.updates_in(&world.dimension) {
            return;
        }
        let scale = 1 << self.scale;
        let center_x = self.center_x;
        let center_z = self.center_z;

        let player_x = player_pos.x as i32;
        let player_z = player_pos.z as i32;

        let start_img_x = ((player_x - center_x) / scale + 64).clamp(0, 127) as usize;
        let start_img_z = ((player_z - center_z) / scale + 64).clamp(0, 127) as usize;

        let radius = 16;
        let (range_x, range_z) = if self.fully_updated {
            (
                (start_img_x.saturating_sub(radius))..(start_img_x + radius).min(128),
                (start_img_z.saturating_sub(radius))..(start_img_z + radius).min(128),
            )
        } else {
            self.fully_updated = true;
            (0..128, 0..128)
        };

        for img_x in range_x {
            let mut prev_y = -1;
            for img_z in range_z.clone() {
                let world_x = (img_x as i32 - 64) * scale + center_x;
                let world_z = (img_z as i32 - 64) * scale + center_z;

                let top_y = world.get_top_block(Vector2::new(world_x, world_z));
                let block = world.get_block(&BlockPos::new(world_x, top_y, world_z));

                let color_base = block.map_color;

                let mut brightness = 2; // Normal
                if prev_y != -1 {
                    if top_y > prev_y {
                        brightness = 3; // High
                    } else if top_y < prev_y {
                        brightness = 1; // Low
                    }
                }
                prev_y = top_y;

                let color = color_base * 4 + brightness;
                self.set_color(img_x, img_z, color);
            }
        }
    }
}

#[derive(Clone)]
pub struct MapDecoration {
    pub icon_type: i32,
    pub x: i8,
    pub z: i8,
    pub direction: i8,
    pub display_name: Option<String>,
}

/// Resolves `minecraft:map_post_processing` (`MapItem.onCraftedPostProcess`) on a crafted map stack.
pub fn resolve_map_post_processing(
    stack: &mut pumpkin_data::item_stack::ItemStack,
    server: &crate::server::Server,
) -> bool {
    use pumpkin_data::data_component::DataComponent;
    use pumpkin_data::data_component_impl::{MapIdImpl, MapPostProcessing, MapPostProcessingImpl};

    let Some(post) = stack
        .get_data_component::<MapPostProcessingImpl>()
        .and_then(|p| p.processing)
    else {
        return false;
    };
    let Some(orig_id) = stack.get_data_component::<MapIdImpl>().map(|m| m.id) else {
        return false;
    };
    let Some(orig_arc) = server.map_manager.get_map(orig_id) else {
        return false;
    };
    let Ok(orig) = orig_arc.try_lock() else {
        return false;
    };
    let new_id = server.next_map_id();
    match post {
        MapPostProcessing::Scale => {
            let new_scale = (orig.scale + 1).min(4);
            let _ = server.map_manager.create_map(
                new_id,
                orig.dimension.clone(),
                orig.center_x,
                orig.center_z,
                new_scale,
            );
        }
        MapPostProcessing::Lock => {
            let new_arc = server.map_manager.create_map(
                new_id,
                orig.dimension.clone(),
                orig.center_x,
                orig.center_z,
                orig.scale,
            );
            if let Ok(mut new_map) = new_arc.try_lock() {
                new_map.locked = true;
                *new_map.colors = *orig.colors;
                new_map.decorations.clone_from(&orig.decorations);
                new_map.dirty = true;
            }
        }
    }
    stack
        .patch
        .retain(|(id, _)| *id != DataComponent::MapPostProcessing);
    stack.set_data_component(MapIdImpl { id: new_id });
    true
}
