use std::collections::HashMap;

use alacritty_terminal::grid::{Dimensions, Grid, GridCell};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};

use crate::GridPoint;

pub(crate) type AnchorId = u64;

/// Buffer positions shared by command markers and graphics placements.
#[derive(Default)]
pub(crate) struct Anchors {
    points: HashMap<AnchorId, GridPoint>,
    next_id: AnchorId,
}

impl Anchors {
    pub fn insert(&mut self, point: GridPoint) -> AnchorId {
        self.next_id += 1;
        self.points.insert(self.next_id, point);
        self.next_id
    }

    pub fn get(&self, id: AnchorId) -> Option<GridPoint> {
        self.points.get(&id).copied()
    }

    pub fn remove(&mut self, id: AnchorId) {
        self.points.remove(&id);
    }

    pub fn clear(&mut self) {
        self.points.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn scroll(&mut self, lines: i32, history: usize) {
        let top = -(history as i32);
        self.points.retain(|_, position| {
            position.line -= lines;
            position.line >= top
        });
    }

    /// Use temporary cell attributes to follow Alacritty's own reflow. Store a
    /// position after the preceding cell when it lies on the edge of a line.
    pub fn before_resize(&self, grid: &mut Grid<Cell>) -> ReflowMarkers {
        let mut markers = ReflowMarkers::default();
        let namespace = uuid::Uuid::new_v4().to_string();
        let mut by_position = HashMap::new();
        for (&id, position) in &self.points {
            let after = position.col > 0;
            let cell_point = Point::new(
                Line(position.line),
                Column(position.col.saturating_sub(1).min(grid.columns() - 1)),
            );
            let index = *by_position
                .entry((cell_point.line.0, cell_point.column.0))
                .or_insert_with(|| {
                    let index = markers.cells.len();
                    let cell = &mut grid[cell_point];
                    let link = Hyperlink::new(Some(index), namespace.clone());
                    let restore = cell.hyperlink();
                    let was_empty = cell.is_empty();
                    if was_empty {
                        cell.flags.insert(Flags::UNDERLINE);
                    }
                    cell.set_hyperlink(Some(link.clone()));
                    markers.cells.insert(link, (restore, was_empty, Vec::new()));
                    index
                });
            let link = Hyperlink::new(Some(index), namespace.clone());
            markers.cells.get_mut(&link).unwrap().2.push((id, after));
        }
        markers
    }

    pub fn after_resize(&mut self, grid: &mut Grid<Cell>, mut markers: ReflowMarkers) {
        self.clear();
        for row in -(grid.history_size() as i32)..grid.screen_lines() as i32 {
            if markers.cells.is_empty() {
                break;
            }
            for col in 0..grid.columns() {
                let point = Point::new(Line(row), Column(col));
                if let Some(link) = grid[point].hyperlink()
                    && let Some((restore, was_empty, points)) = markers.cells.remove(&link)
                {
                    let cell = &mut grid[point];
                    cell.set_hyperlink(restore);
                    if was_empty {
                        cell.flags.remove(Flags::UNDERLINE);
                    }
                    for (id, after) in points {
                        self.points.insert(
                            id,
                            GridPoint {
                                line: row,
                                col: col + usize::from(after),
                            },
                        );
                    }
                }
            }
        }
    }
}

type OriginalCell = (Option<Hyperlink>, bool, Vec<(AnchorId, bool)>);

#[derive(Default)]
pub(crate) struct ReflowMarkers {
    cells: HashMap<Hyperlink, OriginalCell>,
}

pub(crate) fn cursor(grid: &Grid<Cell>) -> GridPoint {
    GridPoint {
        line: grid.cursor.point.line.0,
        col: grid.cursor.point.column.0 + usize::from(grid.cursor.input_needs_wrap),
    }
}

pub(crate) fn row_address(grid: &Grid<Cell>, line: i32) -> usize {
    (&raw const grid[Line(line)][Column(0)]) as usize
}

/// When history is full, the backing allocation of the old first screen row
/// still moves to a negative line. This measures scroll even at the history cap.
pub(crate) fn scroll_distance(grid: &Grid<Cell>, old_top: usize, old_history: usize) -> i32 {
    if row_address(grid, 0) == old_top {
        return 0;
    }
    let history = grid.history_size();
    let grown = history.saturating_sub(old_history);
    if grown > 0 && row_address(grid, -(grown as i32)) == old_top {
        return grown as i32;
    }
    for distance in 1..=history as i32 {
        if row_address(grid, -distance) == old_top {
            return distance;
        }
    }
    // A full history rotation can consume every tracked row in one advance.
    // If history grew, the old top was overwritten by such a rotation.
    if grown > 0 { history as i32 + 1 } else { 0 }
}
