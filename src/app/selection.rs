//! 选区和剪贴板：选字、复制、全选。
//!
//! 框架的网格只认「第几行第几列」，一翻历史、一来新输出，同一个位置上就是别的字了。
//! 所以选区由会话记着：两端记的是行的编号（行滚进历史也不变），每画一次屏就换算回网格上看得见的那一段。
//! 复制时直接从仿真层按行取字，翻出屏幕的部分也在里面。
//!
//! 别处直接改了网格的选区（全选）也认：网格上的和上次写上去的不一样，就以网格上的为准。

use super::*;

/// 选区的一端：行的编号，和列的边界（0 到列数）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Point {
    pub line: u64,
    pub column: usize,
}

type Span = (Point, Point);

/// 正在拖着选：按下处的那个单位（单击是一个点，双击一个词，三击一行），和指针现在的位置
#[derive(Clone, Copy)]
pub(super) struct Drag {
    unit: Span,
    clicks: u32,
    pointer: [f32; 2],
}

#[derive(Default)]
pub(super) struct Held {
    span: Cell<Option<Span>>,
    /// 上次写到网格上的选区
    projected: Cell<Option<(CharGridPosition, CharGridPosition)>>,
    /// 网格现在画的第一行的编号
    top: Cell<u64>,
    /// 记下 `span`、`top` 时是不是在副屏：换了屏，行号就不是一回事了
    alternate: Cell<bool>,
    /// Shift+单击从这里扩展
    anchor: Cell<Option<Point>>,
    drag: Cell<Option<Drag>>,
    /// 指针拖出了网格上下边，正在自己往那边翻
    autoscrolling: Cell<bool>,
}

fn ordered(a: Point, b: Point) -> Option<Span> {
    match a.cmp(&b) {
        std::cmp::Ordering::Less => Some((a, b)),
        std::cmp::Ordering::Greater => Some((b, a)),
        std::cmp::Ordering::Equal => None,
    }
}

impl Session {
    /// 选中的字（没有选中是 `None`）
    pub fn selected_text(&self) -> Option<String> {
        self.adopt_selection();
        let (start, end) = self.held.span.get()?;
        let terminal = self.terminal.borrow();
        if terminal.on_alternate != self.held.alternate.get() {
            return None;
        }
        let rows: Vec<String> = (start.line..=end.line)
            .filter_map(|id| {
                let line = terminal.view_line(id)?;
                let mut from = if id == start.line { start.column } else { 0 };
                let mut to = if id == end.line {
                    end.column.min(line.len())
                } else {
                    line.len()
                };
                // 一端落在宽字中间：扩到整个字
                if line.get(from).is_some_and(|cell| cell.width == 0) {
                    from = from.saturating_sub(1);
                }
                if line.get(to).is_some_and(|cell| cell.width == 0) {
                    to += 1;
                }
                let text: String = line
                    .get(from.min(to)..to)
                    .unwrap_or_default()
                    .iter()
                    .filter(|cell| cell.width != 0)
                    .map(|cell| cell.ch)
                    .collect();
                Some(text.trim_end().to_string())
            })
            .collect();
        Some(rows.join("\n")).filter(|text| !text.is_empty())
    }

    /// 把选中的字放进剪贴板；没有选中什么也不做
    pub fn copy_selection(&self) {
        if let Some(text) = self.selected_text() {
            aureole::clipboard::write_text(text);
        }
    }

    /// 选中屏幕上的全部内容
    pub fn select_all(&self) {
        let [columns, rows] = self.grid.size();
        self.grid.set_selection(Some((
            CharGridPosition::new(0, 0),
            CharGridPosition::new(rows.saturating_sub(1), columns),
        )));
    }

    /// 取消选区
    pub(super) fn clear_selection(&self) {
        self.held.span.set(None);
        self.held.anchor.set(None);
        self.held.drag.set(None);
        self.held.projected.set(None);
        self.grid.set_selection(None);
    }

    /// 选中从 `start` 到 `end` 的内容（可以超出看得见的部分）
    pub(super) fn select_span(&self, start: Point, end: Point) {
        self.held.span.set(ordered(start, end));
        self.held.alternate.set(self.terminal.borrow().on_alternate);
        self.project_selection(self.shown_offset.get());
    }

    /// 网格上的选区被别处改过：换算成行编号记下来。要在重画网格之前调用，网格上还是上次画的内容
    pub(super) fn adopt_selection(&self) {
        let shown = self.grid.selection();
        if shown == self.held.projected.get() {
            return;
        }
        self.held.projected.set(shown);
        let top = self.held.top.get();
        let point = |position: CharGridPosition| Point {
            line: top + position.row as u64,
            column: position.column,
        };
        self.held
            .span
            .set(shown.and_then(|(a, b)| ordered(point(a), point(b))));
    }

    /// 网格刚按 `offset` 画好：把选区里看得见的那一段标上去
    pub(super) fn project_selection(&self, offset: usize) {
        let (top, alternate) = {
            let terminal = self.terminal.borrow();
            let first = terminal.scrollback_len().saturating_sub(offset);
            (terminal.view_line_id(first), terminal.on_alternate)
        };
        self.held.top.set(top);
        if self.held.alternate.replace(alternate) != alternate {
            self.held.span.set(None);
            self.held.anchor.set(None);
            self.held.drag.set(None);
        }
        let [columns, rows] = self.grid.size();
        let bottom = top + rows.saturating_sub(1) as u64;
        let visible = self.held.span.get().and_then(|(start, end)| {
            if end.line < top || start.line > bottom {
                return None;
            }
            let first = if start.line < top {
                CharGridPosition::new(0, 0)
            } else {
                CharGridPosition::new((start.line - top) as usize, start.column.min(columns))
            };
            let last = if end.line > bottom {
                CharGridPosition::new(rows.saturating_sub(1), columns)
            } else {
                CharGridPosition::new((end.line - top) as usize, end.column.min(columns))
            };
            Some((first, last))
        });
        self.grid.set_selection(visible);
        self.held.projected.set(self.grid.selection());
    }

    /// 指针位置对着的那一端：行限制在屏内，列靠近哪条格子边界算哪条
    fn point_at(&self, position: [f32; 2]) -> Option<Point> {
        let (width, height) = self.cell.get()?;
        let [columns, rows] = self.grid.size();
        let row = ((position[1] / height).floor().max(0.0) as usize).min(rows.saturating_sub(1));
        let exact = position[0] / width;
        let mut column = (exact.round().max(0.0) as usize).min(columns);
        let line = self.held.top.get() + row as u64;
        let terminal = self.terminal.borrow();
        // 落在宽字中间：去近的那一边
        if terminal
            .view_line(line)
            .and_then(|cells| cells.get(column))
            .is_some_and(|cell| cell.width == 0)
        {
            column = if exact < column as f32 {
                column - 1
            } else {
                column + 1
            };
        }
        Some(Point { line, column })
    }

    /// 双击选的一串不是空格的字，三击选的整行
    fn unit_at(&self, position: [f32; 2], clicks: u32) -> Option<Span> {
        let line = self.point_at(position)?.line;
        let columns = self.grid.size()[0];
        let whole = |from, to| Some((Point { line, column: from }, Point { line, column: to }));
        if clicks >= 3 {
            return whole(0, columns);
        }
        let width = self.cell.get()?.0;
        let column =
            ((position[0] / width).floor().max(0.0) as usize).min(columns.saturating_sub(1));
        let terminal = self.terminal.borrow();
        let cells = terminal.view_line(line)?;
        let word = |index: usize| {
            cells
                .get(index)
                .is_some_and(|cell| cell.ch != ' ' || cell.width == 0)
        };
        if !word(column) {
            return whole(column, column + 1);
        }
        let from = (0..=column).rev().take_while(|&i| word(i)).last();
        let to = (column..columns).take_while(|&i| word(i)).last();
        whole(from.unwrap_or(column), to.map_or(column + 1, |i| i + 1))
    }

    /// 左键按下开始选字：单击放下起点（Shift 扩展），双击选词，三击选整行
    pub(super) fn begin_selection(&self, position: [f32; 2], clicks: u32, extend: bool) {
        self.adopt_selection();
        let Some(point) = self.point_at(position) else {
            return;
        };
        let (unit, span) = match (clicks, self.held.anchor.get()) {
            (0 | 1, Some(anchor)) if extend => ((anchor, anchor), ordered(anchor, point)),
            (0 | 1, _) => ((point, point), None),
            _ => {
                let Some(unit) = self.unit_at(position, clicks) else {
                    return;
                };
                (unit, ordered(unit.0, unit.1))
            }
        };
        self.held.anchor.set(Some(unit.0));
        self.held.drag.set(Some(Drag {
            unit,
            clicks,
            pointer: position,
        }));
        self.held.span.set(span);
        self.held.alternate.set(self.terminal.borrow().on_alternate);
        self.project_selection(self.shown_offset.get());
    }

    pub(super) fn selecting(&self) -> bool {
        self.held.drag.get().is_some()
    }

    /// 拖到了 `position`（可以在网格外）
    pub(super) fn drag_selection(&self, position: [f32; 2]) {
        let Some(mut drag) = self.held.drag.get() else {
            return;
        };
        drag.pointer = position;
        self.held.drag.set(Some(drag));
        self.extend_drag();
    }

    /// 按指针现在的位置重算选区：指针动了、指针没动但内容翻过去了，都要算
    pub(super) fn extend_drag(&self) {
        let Some(drag) = self.held.drag.get() else {
            return;
        };
        let (a, b) = drag.unit;
        let span = if drag.clicks >= 2 {
            self.unit_at(drag.pointer, drag.clicks)
                .and_then(|(c, d)| ordered(a.min(c), b.max(d)))
        } else {
            self.point_at(drag.pointer)
                .and_then(|point| ordered(a, point))
        };
        self.held.span.set(span);
        self.project_selection(self.shown_offset.get());
    }

    pub(super) fn end_selection(&self) {
        self.held.drag.set(None);
    }

    /// 拖着选的指针离网格上下边有多远：负数在上面，正数在下面，在里面是 0
    fn drag_overshoot(&self) -> f32 {
        let (Some(drag), Some((_, height))) = (self.held.drag.get(), self.cell.get()) else {
            return 0.0;
        };
        let bottom = height * self.grid.size()[1] as f32;
        let y = drag.pointer[1];
        if y < 0.0 {
            y
        } else if y > bottom {
            y - bottom
        } else {
            0.0
        }
    }

    /// 拖出网格上下边时自己往那边翻，离得越远翻得越快，直到指针回来或松开
    pub(super) fn autoscroll_selection(self: &Rc<Self>) {
        if self.drag_overshoot() == 0.0 || self.held.autoscrolling.replace(true) {
            return;
        }
        let session = Rc::downgrade(self);
        aureole::detached(|| {
            aureole::spawn_local(async move {
                loop {
                    aureole::sleep(ms(50)).await;
                    let Some(session) = session.upgrade() else {
                        return;
                    };
                    let overshoot = session.drag_overshoot();
                    if overshoot == 0.0 {
                        session.held.autoscrolling.set(false);
                        return;
                    }
                    let lines = 1 + (overshoot.abs() / 40.0) as isize;
                    session.scroll_back(if overshoot < 0.0 { lines } else { -lines });
                }
            })
        });
    }
}
