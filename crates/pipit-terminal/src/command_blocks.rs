use std::collections::VecDeque;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};

use crate::GridPoint;
use crate::anchors::{AnchorId, Anchors};

const MAX_BLOCKS: usize = 2048;
const MAX_COPY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandMark {
    Prompt,
    Input,
    Output,
    Finished(Option<i32>),
}

impl CommandMark {
    pub(crate) fn parse(parts: &str) -> Option<Self> {
        let (mark, rest) = parts.split_once(';').unwrap_or((parts, ""));
        match mark {
            "A" => Some(Self::Prompt),
            "B" => Some(Self::Input),
            "C" => Some(Self::Output),
            "D" => Some(Self::Finished(rest.split(';').next()?.parse().ok())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandBlock {
    pub id: u64,
    pub prompt: GridPoint,
    pub input: Option<GridPoint>,
    pub output: Option<GridPoint>,
    pub end: Option<GridPoint>,
    pub exit_code: Option<i32>,
}

#[derive(Default)]
pub(crate) struct CommandBlocks {
    index: VecDeque<BlockAnchors>,
}

struct BlockAnchors {
    prompt: AnchorId,
    input: Option<AnchorId>,
    output: Option<AnchorId>,
    end: Option<AnchorId>,
    exit_code: Option<i32>,
}

impl BlockAnchors {
    fn resolve(&self, anchors: &Anchors) -> Option<CommandBlock> {
        Some(CommandBlock {
            id: self.prompt,
            prompt: anchors.get(self.prompt)?,
            input: self.input.and_then(|id| anchors.get(id)),
            output: self.output.and_then(|id| anchors.get(id)),
            end: self.end.and_then(|id| anchors.get(id)),
            exit_code: self.exit_code,
        })
    }

    fn release(self, anchors: &mut Anchors) {
        anchors.remove(self.prompt);
        for id in [self.input, self.output, self.end].into_iter().flatten() {
            anchors.remove(id);
        }
    }
}

impl CommandBlocks {
    pub fn mark(&mut self, mark: CommandMark, point: GridPoint, anchors: &mut Anchors) {
        if mark == CommandMark::Prompt {
            if let Some(previous) = self.index.back_mut()
                && previous.end.is_none()
            {
                if previous.output.is_some() {
                    previous.end = Some(anchors.insert(point));
                } else if let Some(previous) = self.index.pop_back() {
                    previous.release(anchors);
                }
            }
            self.index.push_back(BlockAnchors {
                prompt: anchors.insert(point),
                input: None,
                output: None,
                end: None,
                exit_code: None,
            });
            while self.index.len() > MAX_BLOCKS {
                self.index.pop_front().unwrap().release(anchors);
            }
            return;
        }
        let Some(block) = self.index.back_mut() else {
            return;
        };
        if block.end.is_some() || anchors.get(block.prompt).is_none() {
            return;
        }
        match mark {
            CommandMark::Input if block.input.is_none() && block.output.is_none() => {
                block.input = Some(anchors.insert(point));
            }
            CommandMark::Output if block.output.is_none() => {
                block.output = Some(anchors.insert(point));
            }
            CommandMark::Finished(code) if block.output.is_some() => {
                block.end = Some(anchors.insert(point));
                block.exit_code = code;
            }
            _ => {}
        }
    }

    pub fn prune(&mut self, anchors: &mut Anchors) {
        self.index.retain(|block| {
            if anchors.get(block.prompt).is_some() {
                return true;
            }
            for id in [block.input, block.output, block.end].into_iter().flatten() {
                anchors.remove(id);
            }
            false
        });
    }

    pub fn blocks<'a>(
        &'a self,
        anchors: &'a Anchors,
    ) -> impl DoubleEndedIterator<Item = CommandBlock> + 'a {
        self.index.iter().filter_map(|block| block.resolve(anchors))
    }
}

pub(crate) fn text_range(grid: &Grid<Cell>, from: GridPoint, to: GridPoint) -> Option<String> {
    if from > to {
        return None;
    }
    let columns = grid.columns();
    let mut text = String::new();
    for line in from.line..=to.line {
        let row = &grid[Line(line)];
        let start = if line == from.line { from.col } else { 0 };
        let end = if line == to.line {
            to.col.min(columns)
        } else {
            columns
        };
        let line_begin = text.len();
        for column in start..end {
            let cell = &row[Column(column)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            text.push(cell.c);
            if let Some(marks) = cell.zerowidth() {
                text.extend(marks);
            }
            if text.len() > MAX_COPY_BYTES {
                return None;
            }
        }
        if !row[Column(columns - 1)].flags.contains(Flags::WRAPLINE) {
            text.truncate(line_begin + text[line_begin..].trim_end_matches(' ').len());
            if line < to.line {
                text.push('\n');
            }
        }
    }
    text.truncate(text.trim_end_matches('\n').len());
    Some(text)
}
