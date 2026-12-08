use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::{
    CInitializeWorldBorder, CSetBorderCenter, CSetBorderLerpSize, CSetBorderSize,
    CSetBorderWarningDelay, CSetBorderWarningDistance,
};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::Entity;
use crate::net::java::JavaClient;

use super::World;

pub struct Worldborder {
    pub center_x: f64,
    pub center_z: f64,
    pub old_diameter: f64,
    pub new_diameter: f64,
    pub speed: i64,
    pub portal_teleport_boundary: i32,
    pub warning_blocks: i32,
    pub warning_time: i32,
    pub damage_per_block: f64,
    pub buffer: f64,
}

impl Worldborder {
    #[must_use]
    pub const fn new(
        x: f64,
        z: f64,
        diameter: f64,
        speed: i64,
        warning_blocks: i32,
        warning_time: i32,
    ) -> Self {
        Self {
            center_x: x,
            center_z: z,
            old_diameter: diameter,
            new_diameter: diameter,
            speed,
            portal_teleport_boundary: 29_999_984,
            warning_blocks,
            warning_time,
            damage_per_block: 0.0,
            buffer: 0.0,
        }
    }

    /// Reads the `data` compound of vanilla's `world_border.dat`.
    #[must_use]
    pub fn from_nbt(data: &NbtCompound) -> Self {
        let size = data.get_double("size").unwrap_or(5.999_996_8E7);
        let mut border = Self::new(
            data.get_double("center_x").unwrap_or(0.0),
            data.get_double("center_z").unwrap_or(0.0),
            size,
            0,
            data.get_int("warning_blocks").unwrap_or(5),
            data.get_int("warning_time").unwrap_or(15),
        );
        border.damage_per_block = data.get_double("damage_per_block").unwrap_or(0.2);
        border.buffer = data.get_double("safe_zone").unwrap_or(5.0);
        // A border saved mid-lerp carries on towards its target for the time it had left.
        let lerp_time = data.get_long("lerp_time").unwrap_or(0);
        if lerp_time > 0 {
            border.new_diameter = data.get_double("lerp_target").unwrap_or(size);
            border.speed = lerp_time;
        }
        border
    }

    /// The `data` compound of vanilla's `world_border.dat`. PEX does not track how far a lerp
    /// has run, so the border is saved at its target size.
    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut data = NbtCompound::new();
        data.put_double("center_x", self.center_x);
        data.put_double("center_z", self.center_z);
        data.put_double("damage_per_block", self.damage_per_block);
        data.put_double("safe_zone", self.buffer);
        data.put_int("warning_blocks", self.warning_blocks);
        data.put_int("warning_time", self.warning_time);
        data.put_double("size", self.new_diameter);
        data.put_long("lerp_time", 0);
        data.put_double("lerp_target", self.new_diameter);
        data
    }

    pub fn init_client(&self, client: &JavaClient) {
        if let Ok(data) = client.serialize_packet(&CInitializeWorldBorder::new(
            self.center_x,
            self.center_z,
            self.old_diameter,
            self.new_diameter,
            self.speed.into(),
            self.portal_teleport_boundary.into(),
            self.warning_blocks.into(),
            self.warning_time.into(),
        )) {
            client.try_enqueue_packet(data);
        }
    }

    pub fn set_center(&mut self, world: &World, x: f64, z: f64) {
        self.center_x = x;
        self.center_z = z;

        world.broadcast_packet_all(&CSetBorderCenter::new(self.center_x, self.center_z));
    }

    pub fn set_diameter(&mut self, world: &World, diameter: f64, speed: Option<i64>) {
        self.old_diameter = self.new_diameter;
        self.new_diameter = diameter;

        match speed {
            Some(speed) => {
                world.broadcast_packet_all(&CSetBorderLerpSize::new(
                    self.old_diameter,
                    self.new_diameter,
                    speed.into(),
                ));
            }
            None => {
                world.broadcast_packet_all(&CSetBorderSize::new(self.new_diameter));
            }
        }
    }

    pub fn add_diameter(&mut self, world: &World, offset: f64, speed: Option<i64>) {
        self.set_diameter(world, self.new_diameter + offset, speed);
    }

    pub fn set_warning_delay(&mut self, world: &World, delay: i32) {
        self.warning_time = delay;

        world.broadcast_packet_all(&CSetBorderWarningDelay::new(self.warning_time.into()));
    }

    pub fn set_warning_distance(&mut self, world: &World, distance: i32) {
        self.warning_blocks = distance;

        world.broadcast_packet_all(&CSetBorderWarningDistance::new(self.warning_blocks.into()));
    }

    pub const fn set_damage_buffer(&mut self, buffer: f64) {
        self.buffer = buffer;
    }

    pub const fn set_damage_per_block(&mut self, damage: f64) {
        self.damage_per_block = damage;
    }

    pub fn reset(&mut self, world: &World) {
        self.center_x = 0.0;
        self.center_z = 0.0;
        self.old_diameter = 29_999_984.0;
        self.new_diameter = 29_999_984.0;
        self.speed = 0;
        self.portal_teleport_boundary = 29_999_984;
        self.warning_blocks = 5;
        self.warning_time = 15;
        self.damage_per_block = 0.2;
        self.buffer = 5.0;

        world.broadcast_packet_all(&CInitializeWorldBorder::new(
            self.center_x,
            self.center_z,
            self.old_diameter,
            self.new_diameter,
            self.speed.into(),
            self.portal_teleport_boundary.into(),
            self.warning_blocks.into(),
            self.warning_time.into(),
        ));
    }

    #[must_use]
    pub fn get_distance_to_border(&self, x: f64, z: f64) -> f64 {
        let half = self.new_diameter / 2.0;
        let from_west = x - (self.center_x - half);
        let from_east = self.center_x + half - x;
        let from_north = z - (self.center_z - half);
        let from_south = self.center_z + half - z;
        from_west.min(from_east).min(from_north).min(from_south)
    }

    /// Pulls `x` and `z` just inside the border.
    #[must_use]
    pub fn clamp_to_bounds(&self, position: Vector3<f64>) -> Vector3<f64> {
        let half = self.new_diameter / 2.0;
        let inset = f64::from(1.0e-5f32);
        Vector3::new(
            position
                .x
                .clamp(self.center_x - half, self.center_x + half - inset),
            position.y,
            position
                .z
                .clamp(self.center_z - half, self.center_z + half - inset),
        )
    }

    #[must_use]
    pub fn is_within_bounds(&self, x: f64, z: f64, margin: f64) -> bool {
        let half = self.new_diameter / 2.0;
        x >= self.center_x - half - margin
            && x < self.center_x + half + margin
            && z >= self.center_z - half - margin
            && z < self.center_z + half + margin
    }

    #[must_use]
    pub fn is_inside_close_to_border(&self, entity: &Entity, bounding_box: &BoundingBox) -> bool {
        let size = (bounding_box.max.x - bounding_box.min.x)
            .abs()
            .max((bounding_box.max.z - bounding_box.min.z).abs())
            .max(1.0);
        let pos = entity.pos.load();
        self.get_distance_to_border(pos.x, pos.z) < size * 2.0
            && self.is_within_bounds(pos.x, pos.z, size)
    }

    #[must_use]
    pub fn collision_shape_contains(&self, bounding_box: &BoundingBox) -> bool {
        let half = self.new_diameter / 2.0;
        let min_x = (self.center_x - half).floor();
        let max_x = (self.center_x + half).ceil();
        let min_z = (self.center_z - half).floor();
        let max_z = (self.center_z + half).ceil();
        bounding_box.min.x >= min_x
            && bounding_box.max.x <= max_x
            && bounding_box.min.z >= min_z
            && bounding_box.max.z <= max_z
    }

    #[must_use]
    pub fn contains(&self, x: f64, z: f64) -> bool {
        self.is_within_bounds(x, z, 0.0)
    }

    /// Vanilla `WorldBorder.isWithinBounds(AABB)`: checks half-open `[min, max)` border bounds.
    #[must_use]
    pub fn is_within_bounds_aabb(&self, bounding_box: &BoundingBox) -> bool {
        let inset = f64::from(1.0e-5f32);
        self.is_within_bounds(bounding_box.min.x, bounding_box.min.z, 0.0)
            && self.is_within_bounds(bounding_box.max.x - inset, bounding_box.max.z - inset, 0.0)
    }

    /// Vanilla `WorldBorder.isWithinBounds(BlockPos)`: only the block's minimum corner has to be
    /// inside, unlike `contains_block`.
    #[must_use]
    pub fn is_within_bounds(&self, pos: &BlockPos) -> bool {
        self.contains(f64::from(pos.0.x), f64::from(pos.0.z))
    }

    #[must_use]
    pub fn contains_block(&self, x: i32, z: i32) -> bool {
        self.contains(f64::from(x), f64::from(z))
            && self.contains(f64::from(x + 1), f64::from(z + 1))
    }

    #[must_use]
    pub fn clamp_block(&self, x: i32, z: i32) -> (i32, i32) {
        let half = self.new_diameter / 2.0;
        // A border narrower than one block spans no block boundary, leaving `max`
        // below `min`. `Ord::clamp` panics on an inverted range, so collapse the
        // range onto the single block that holds the centre instead.
        let min_x = (self.center_x - half).floor() as i32;
        let max_x = ((self.center_x + half).floor() as i32 - 1).max(min_x);
        let min_z = (self.center_z - half).floor() as i32;
        let max_z = ((self.center_z + half).floor() as i32 - 1).max(min_z);
        (x.clamp(min_x, max_x), z.clamp(min_z, max_z))
    }

    /// Clamps a position into the border on the horizontal axes.
    #[must_use]
    pub fn clamp_to_bound(&self, x: f64, z: f64) -> (f64, f64) {
        // Unlike `f64::clamp`, an inverted range does not panic.
        let clamp = |value: f64, min: f64, max: f64| if value < min { min } else { value.min(max) };
        let half = self.new_diameter / 2.0;
        let margin = f64::from(1.0E-5f32);
        (
            clamp(x, self.center_x - half, self.center_x + half - margin),
            clamp(z, self.center_z - half, self.center_z + half - margin),
        )
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_util::math::boundingbox::BoundingBox;
    use pumpkin_util::math::vector3::Vector3;

    use super::Worldborder;

    fn centered_border(diameter: f64) -> Worldborder {
        Worldborder::new(0.0, 0.0, diameter, 0, 5, 300)
    }

    #[test]
    fn the_border_survives_a_save_in_vanilla_fields() {
        let mut border = Worldborder::new(120.5, -40.0, 900.0, 0, 7, 20);
        border.damage_per_block = 0.5;
        border.buffer = 3.0;

        let data = border.to_nbt();
        assert_eq!(data.get_double("size"), Some(900.0));
        assert_eq!(data.get_long("lerp_time"), Some(0));
        let loaded = Worldborder::from_nbt(&data);

        assert_eq!(
            (loaded.center_x, loaded.center_z, loaded.new_diameter),
            (120.5, -40.0, 900.0)
        );
        assert_eq!((loaded.warning_blocks, loaded.warning_time), (7, 20));
        assert_eq!((loaded.damage_per_block, loaded.buffer), (0.5, 3.0));
        assert_eq!(loaded.speed, 0);
    }

    /// Vanilla saves `damage_per_block` and `safe_zone` as doubles; PEX kept them as f32 and
    /// wrote `0.2` back as `0.20000000298023224` (found by the world round trip).
    #[test]
    fn vanilla_border_doubles_are_written_back_exactly() {
        let mut data = Worldborder::new(0.0, 0.0, 100.0, 0, 5, 15).to_nbt();
        data.put_double("damage_per_block", 0.2);
        data.put_double("safe_zone", 5.1);

        let saved = Worldborder::from_nbt(&data).to_nbt();

        assert_eq!(saved.get_double("damage_per_block"), Some(0.2));
        assert_eq!(saved.get_double("safe_zone"), Some(5.1));
    }

    #[test]
    fn a_border_saved_mid_lerp_resumes_towards_its_target() {
        let mut data = Worldborder::new(0.0, 0.0, 100.0, 0, 5, 15).to_nbt();
        data.put_long("lerp_time", 4000);
        data.put_double("lerp_target", 20.0);

        let loaded = Worldborder::from_nbt(&data);

        assert_eq!((loaded.old_diameter, loaded.new_diameter), (100.0, 20.0));
        assert_eq!(loaded.speed, 4000);
    }

    /// `find_safe_location` only falls through to the `clamp_block` fallback
    /// because a zero-width border rejects every candidate it scans: `contains`
    /// reduces to `x >= center && x < center`, which no coordinate satisfies.
    #[test]
    fn a_zero_width_border_contains_no_block() {
        let border = centered_border(0.0);

        assert!(!border.contains_block(0, 0));
        assert!(
            (-32..=32).all(|x| (-32..=32).all(|z| !border.contains_block(x, z))),
            "a zero-width border should contain no block in the portal search area"
        );
    }

    /// `/worldborder set 0` is accepted, because the command's consumer is
    /// `BoundedNumArgumentConsumer::new().min(0.0)` and that bound is inclusive.
    #[test]
    fn clamp_block_handles_a_zero_width_border() {
        let border = centered_border(0.0);

        assert_eq!(border.clamp_block(0, 0), (0, 0));
        assert_eq!(border.clamp_block(100, -100), (0, 0));
    }

    /// A centre off the block grid puts both edges inside the same block, so the
    /// border spans no block boundary even though its diameter is not zero.
    #[test]
    fn clamp_block_handles_a_border_narrower_than_one_block() {
        let border = Worldborder::new(0.5, 0.5, 0.5, 0, 5, 300);

        assert_eq!(border.clamp_block(100, -100), (0, 0));
    }

    #[test]
    fn clamp_block_still_clamps_a_normal_border() {
        let border = centered_border(10.0);

        assert_eq!(border.clamp_block(100, 100), (4, 4));
        assert_eq!(border.clamp_block(-100, -100), (-5, -5));
        assert_eq!(border.clamp_block(2, -3), (2, -3));
    }

    #[test]
    fn is_within_bounds_aabb_checks_unrounded_border_edges() {
        let border = centered_border(3.0); // [-1.5, 1.5)
        let inside = BoundingBox::new(Vector3::new(-1.5, 0.0, -1.5), Vector3::new(1.5, 2.0, 1.5));
        let crossing_max =
            BoundingBox::new(Vector3::new(1.0, 0.0, 0.0), Vector3::new(1.51, 2.0, 1.0));
        let outside_min =
            BoundingBox::new(Vector3::new(-1.51, 0.0, 0.0), Vector3::new(0.0, 2.0, 1.0));

        assert!(border.is_within_bounds_aabb(&inside));
        assert!(!border.is_within_bounds_aabb(&crossing_max));
        assert!(!border.is_within_bounds_aabb(&outside_min));
    }
}
