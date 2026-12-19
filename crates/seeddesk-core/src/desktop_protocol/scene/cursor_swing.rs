use super::*;

/// The most pieces a swinging pointer may be jointed into: more than fit in
/// a cursor's reach at any sensible size.
pub const MAX_CURSOR_SWING_LINKS: usize = 64;
/// Minimum piece mass (1/1000 unit); springs stiffer than one simulation step can follow clamp to
/// holding rigidly for that step instead of diverging.
pub const MIN_CURSOR_SWING_MASS_PERMILLE: u32 = 1;
/// The largest value a sleeping pointer's sag may take.
pub const MAX_CURSOR_SWING_QUANTITY: u32 = 200_000;
/// How slowly a swing's own time may run against the broker's clock, and how
/// fast, in thousandths: every frame of a faster swing simulates that much
/// more, and must still be done within one refresh.
pub const MIN_CURSOR_SWING_TIME_SCALE_PERMILLE: u32 = 10;
pub const MAX_CURSOR_SWING_TIME_SCALE_PERMILLE: u32 = 10_000;
/// How much smaller and how much larger a swing's pieces may be in its
/// physics than they are drawn, in thousandths.
pub const MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE: u32 = 10;
pub const MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE: u32 = 1_000_000;

/// Rigid-chain cursor swing about a fixed hotspot: generation supplies geometry and physics, while
/// the broker simulates on its own clock per display refresh without round-trips.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorSwing {
    /// Ordered from hotspot outwards; each link's `spans` sequentially partitions the cursor's
    /// spans and must sum to the cursor's total.
    pub links: Vec<CursorSwingLink>,
    /// Where the last piece ends, in scene units from the hotspot, in the
    /// drawing as declared: its weight hangs there unless it says otherwise.
    pub end: [i32; 2],
    pub physics: CursorSwingPhysics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorSwingLink {
    pub spans: u32,
    /// The point this piece turns about, in scene units from the hotspot, in
    /// the drawing as declared. The first piece turns about the hotspot
    /// itself, `[0, 0]`.
    pub joint: [i32; 2],
    /// Center of mass in scene units from hotspot (`None` defaults to next link's `joint` or
    /// `swing.end`); child attachment still uses the next link's `joint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<[i32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mass_permille: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stiffness: Option<u32>,
}

impl CursorSwingLink {
    #[must_use]
    pub const fn new(spans: u32, joint: [i32; 2]) -> Self {
        Self {
            spans,
            joint,
            weight: None,
            mass_permille: None,
            stiffness: None,
        }
    }
}

/// The physics a swinging pointer obeys. Lengths are logical pixels and every
/// rate is per second of the broker's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorSwingPhysics {
    /// Default piece mass in thousandths of unit weight; scales stiffness, drag, and spin
    /// accelerations inversely, while gravity affects all masses equally.
    pub mass_permille: u32,
    /// How strongly a piece of unit weight is drawn back to its declared
    /// slant against the piece it hangs from: angular acceleration per radian
    /// of turn, in radians per second squared.
    pub stiffness: u32,
    /// How much of its speed through the air a piece of unit weight loses
    /// each second, in thousandths.
    pub drag_permille: u32,
    /// How strongly every piece is pulled downwards, in logical pixels per
    /// second squared.
    pub gravity: u32,
    /// How fast a pointer button's press turns a chain of unit weight, in
    /// thousandths of a radian per second.
    pub press_spin: u32,
    /// How fast one notch of the scroll wheel turns a chain of unit weight,
    /// in thousandths of a radian per second; scrolling down turns it
    /// clockwise.
    pub wheel_spin: u32,
    /// Whether a piece swinging past the edge of every display bounces back
    /// rather than swinging on out of sight.
    pub bounce: bool,
    /// Relative angular velocity lost per second between adjacent links (permille): damps internal
    /// flailing while leaving the chain's overall swing undamped.
    #[serde(default)]
    pub joint_friction_permille: u32,
    /// How fast the swing's own time runs against the broker's clock, in
    /// thousandths: at 500 everything swings, falls and settles half as fast,
    /// at 2000 twice as fast. The hand carrying the pointer keeps real time.
    #[serde(default = "unit_scale")]
    pub time_scale_permille: u32,
    /// Scales piece lengths for physics (permille) without changing drawn size: e.g. 4000 simulates
    /// 4x longer links, halving pendulum frequency and reducing hand-motion torque.
    #[serde(default = "unit_scale")]
    pub length_scale_permille: u32,
}

const fn unit_scale() -> u32 {
    1_000
}

impl CursorSwing {
    pub fn validate(&self, spans: usize) -> Result<()> {
        let extent = MAX_CURSOR_EXTENT * SCENE_UNITS_PER_PIXEL;
        if self.links.is_empty() || self.links.len() > MAX_CURSOR_SWING_LINKS {
            bail!(
                "a swinging cursor has {} pieces, outside the 1..={MAX_CURSOR_SWING_LINKS} the \
                 broker swings",
                self.links.len()
            );
        }
        if self.links[0].joint != [0, 0] {
            bail!("a swinging cursor's first piece must turn about the hotspot");
        }
        let covered = self
            .links
            .iter()
            .map(|link| u64::from(link.spans))
            .sum::<u64>();
        if self.links.iter().any(|link| link.spans == 0) || covered != spans as u64 {
            bail!(
                "a swinging cursor's pieces cover {covered} spans, and every piece must cover at \
                 least one of the {spans} the cursor declares"
            );
        }
        let points = self
            .links
            .iter()
            .flat_map(|link| std::iter::once(link.joint).chain(link.weight))
            .chain(std::iter::once(self.end))
            .collect::<Vec<_>>();
        if points
            .iter()
            .flatten()
            .any(|value| !(-extent..=extent).contains(value))
        {
            bail!("a swinging cursor's joints must lie within {extent} scene units of the hotspot");
        }
        // A piece whose weight lies on its joint has no direction to swing in.
        if (0..self.links.len()).any(|index| {
            let [from, to] = self.reach(index);
            let dx = i64::from(to[0]) - i64::from(from[0]);
            let dy = i64::from(to[1]) - i64::from(from[1]);
            let half = i64::from(SCENE_UNITS_PER_PIXEL / 2);
            dx * dx + dy * dy < half * half
        }) {
            bail!(
                "every piece of a swinging cursor must hang its weight at least half a pixel from \
                 its joint"
            );
        }
        let physics = self.physics;
        let masses = std::iter::once(physics.mass_permille)
            .chain(self.links.iter().filter_map(|link| link.mass_permille));
        for mass in masses {
            if mass < MIN_CURSOR_SWING_MASS_PERMILLE {
                bail!("a piece of a swinging cursor weighs nothing");
            }
        }
        if !(MIN_CURSOR_SWING_TIME_SCALE_PERMILLE..=MAX_CURSOR_SWING_TIME_SCALE_PERMILLE)
            .contains(&physics.time_scale_permille)
        {
            bail!(
                "a swinging cursor's time runs at {} thousandths, outside the \
                 {MIN_CURSOR_SWING_TIME_SCALE_PERMILLE}..={MAX_CURSOR_SWING_TIME_SCALE_PERMILLE} the \
                 broker swings",
                physics.time_scale_permille
            );
        }
        if !(MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE..=MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE)
            .contains(&physics.length_scale_permille)
        {
            bail!(
                "a swinging cursor is {} thousandths of its size in its physics, outside the \
                 {MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE}..={MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE} \
                 the broker swings",
                physics.length_scale_permille
            );
        }
        Ok(())
    }

    /// Where piece `index` turns about and where its weight hangs, in scene
    /// units from the hotspot, in the drawing as declared.
    #[must_use]
    pub fn reach(&self, index: usize) -> [[i32; 2]; 2] {
        let link = self.links[index];
        let far = self
            .links
            .get(index + 1)
            .map_or(self.end, |next| next.joint);
        [link.joint, link.weight.unwrap_or(far)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swing() -> CursorSwing {
        CursorSwing {
            links: vec![
                CursorSwingLink::new(2, [0, 0]),
                CursorSwingLink::new(1, [0, 8 * SCENE_UNITS_PER_PIXEL]),
            ],
            end: [4 * SCENE_UNITS_PER_PIXEL, 14 * SCENE_UNITS_PER_PIXEL],
            physics: CursorSwingPhysics {
                mass_permille: 1000,
                stiffness: 150,
                drag_permille: 4000,
                gravity: 0,
                press_spin: 12_000,
                wheel_spin: 6_000,
                bounce: true,
                joint_friction_permille: 0,
                time_scale_permille: 1_000,
                length_scale_permille: 1_000,
            },
        }
    }

    #[test]
    fn a_chain_covering_the_cursor_is_accepted_and_every_defect_refused() {
        swing().validate(3).unwrap();
        assert!(swing().validate(4).is_err());
        let mut moved = swing();
        moved.links[0].joint = [1, 0];
        assert!(moved.validate(3).is_err());
        let mut short = swing();
        short.end = short.links[1].joint;
        assert!(short.validate(3).is_err());
        let mut empty = swing();
        empty.links[0].spans = 0;
        empty.links[1].spans = 3;
        assert!(empty.validate(3).is_err());
        let mut weightless = swing();
        weightless.physics.mass_permille = 0;
        assert!(weightless.validate(3).is_err());
        let mut extreme = swing();
        extreme.physics.mass_permille = u32::MAX;
        extreme.physics.stiffness = u32::MAX;
        extreme.physics.gravity = u32::MAX;
        extreme.physics.press_spin = u32::MAX;
        extreme.validate(3).unwrap();
        let mut long = swing();
        long.links = vec![long.links[0]; MAX_CURSOR_SWING_LINKS + 1];
        assert!(long.validate(3).is_err());
        let text = serde_json::to_string(&swing()).unwrap();
        assert_eq!(serde_json::from_str::<CursorSwing>(&text).unwrap(), swing());
    }

    #[test]
    fn a_piece_may_carry_its_own_weight_and_spring_within_bounds() {
        let mut own = swing();
        own.links[0].weight = Some([2 * SCENE_UNITS_PER_PIXEL, 4 * SCENE_UNITS_PER_PIXEL]);
        own.links[1].mass_permille = Some(200);
        own.links[1].stiffness = Some(0);
        own.physics.joint_friction_permille = 30_000;
        own.validate(3).unwrap();
        assert_eq!(own.reach(0)[1], own.links[0].weight.unwrap());
        assert_eq!(own.reach(1), [own.links[1].joint, own.end]);
        let text = serde_json::to_string(&own).unwrap();
        assert_eq!(serde_json::from_str::<CursorSwing>(&text).unwrap(), own);
        let mut on_joint = own.clone();
        on_joint.links[0].weight = Some([0, 0]);
        assert!(on_joint.validate(3).is_err());
        let mut weightless = own.clone();
        weightless.links[1].mass_permille = Some(0);
        assert!(weightless.validate(3).is_err());
        for scale in [
            MIN_CURSOR_SWING_TIME_SCALE_PERMILLE - 1,
            MAX_CURSOR_SWING_TIME_SCALE_PERMILLE + 1,
        ] {
            let mut timed = own.clone();
            timed.physics.time_scale_permille = scale;
            assert!(timed.validate(3).is_err(), "{scale}");
        }
        for scale in [
            MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE - 1,
            MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE + 1,
        ] {
            let mut sized = own.clone();
            sized.physics.length_scale_permille = scale;
            assert!(sized.validate(3).is_err(), "{scale}");
        }
    }
}
