//! The control-point lattice a bent window is drawn through: what a theme bundle's module answers
//! for a window it bends, and what the broker draws (`Deformation`).

/// A window bend's control points: `columns` across and `rows` down, laid
/// evenly over the window from its top left, row by row, each moved by its
/// offset in logical pixels and shaded from -1, white, to 1, black.
#[derive(Clone, Debug, PartialEq)]
pub struct Lattice {
    pub columns: u8,
    pub rows: u8,
    /// Whether the bend passes smoothly through the points or runs straight
    /// between them, keeping a crease on each of the lattice's lines.
    pub smooth: bool,
    pub offsets: Vec<[f32; 2]>,
    pub shade: Vec<f32>,
}

impl Lattice {
    #[must_use]
    pub fn is_flat(&self) -> bool {
        self.offsets.iter().all(|offset| *offset == [0.0, 0.0])
            && self.shade.iter().all(|shade| *shade == 0.0)
    }

    #[must_use]
    pub fn flat() -> Self {
        Self {
            columns: 2,
            rows: 2,
            smooth: false,
            offsets: vec![[0.0, 0.0]; 4],
            shade: vec![0.0; 4],
        }
    }
}
