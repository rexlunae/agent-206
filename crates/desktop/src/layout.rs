//! How wide the user keeps the sidebar and the lists beside the pages: moved
//! by their right edges, with the mouse or the arrow keys, and kept on this
//! computer.
use crate::ui::Colors;
use a206_runtime::connection::{self, ConnectionError};
use gpui_kit::component::InteractiveElementExt as _;
use gpui_kit::component::resizable::{HandleEdge, resize_handle};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Axis, Context, DragMoveEvent, Empty, Global, KeyDownEvent, Orientation, Role,
    Task, Window, div, px,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

/// Where the widths are, in the profile.
const FILE: &str = "desktop.toml";
/// The sidebar while it shows its icons alone.
const FOLDED: f32 = 56.;
/// What the page beside the lists keeps in the narrowest window.
const PAGE: f32 = 320.;
/// An arrow key moves an edge this far, and with Shift five times as far.
const STEP: f32 = 8.;

/// A column whose right edge can be moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Sidebar,
    Chat,
    Agents,
    Memory,
    Files,
    Settings,
}

impl Column {
    pub fn title(self) -> &'static str {
        match self {
            Self::Sidebar => "Sidebar",
            Self::Chat => "Chat",
            Self::Agents => "Agents",
            Self::Memory => "Memory",
            Self::Files => "Files & git",
            Self::Settings => "Settings",
        }
    }

    /// Its name in the file.
    fn key(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Chat => "chat",
            Self::Agents => "agents",
            Self::Memory => "memory",
            Self::Files => "files",
            Self::Settings => "settings",
        }
    }

    /// Its width until the user changes it.
    fn usual(self) -> f32 {
        match self {
            Self::Sidebar => 212.,
            _ => 280.,
        }
    }

    fn least(self) -> f32 {
        match self {
            Self::Sidebar => 160.,
            _ => 200.,
        }
    }

    fn most(self) -> f32 {
        match self {
            Self::Sidebar => 360.,
            _ => 480.,
        }
    }
}

/// The widths as the file has them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    widths: BTreeMap<String, f32>,
}

pub struct Layout {
    /// Whether the sidebar shows its labels beside its icons.
    pub sidebar_open: bool,
    kept: Kept,
    /// The profile that keeps the widths.
    root: Option<PathBuf>,
    /// Waits for the last change before the file is written.
    saving: Option<Task<()>>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            sidebar_open: true,
            kept: Kept::default(),
            root: None,
            saving: None,
        }
    }
}

impl Global for Layout {}

impl Layout {
    /// How wide `column` is in a window `window` wide.
    fn width(&self, column: Column, window: f32) -> f32 {
        if column == Column::Sidebar && !self.sidebar_open {
            return FOLDED;
        }
        let kept = self.kept.widths.get(column.key()).copied();
        kept.filter(|width| width.is_finite())
            .unwrap_or(column.usual())
            .clamp(column.least(), self.limit(column, window))
    }

    /// The widest `column` can be there: a list and a page still fit beside
    /// the sidebar, and a page beside a list.
    fn limit(&self, column: Column, window: f32) -> f32 {
        let room = match column {
            Column::Sidebar => window - Column::Chat.least(),
            _ => window - self.width(Column::Sidebar, window),
        };
        (room - PAGE).clamp(column.least(), column.most())
    }
}

/// Whether the sidebar shows its labels.
pub fn sidebar_open(cx: &App) -> bool {
    cx.try_global::<Layout>()
        .is_none_or(|layout| layout.sidebar_open)
}

pub fn toggle_sidebar(cx: &mut App) {
    let layout = cx.default_global::<Layout>();
    layout.sidebar_open = !layout.sidebar_open;
}

/// Take the widths the profile at `root` keeps, and keep them there.
pub fn load(root: &Path, cx: &mut App) {
    borrow(root, cx);
    cx.default_global::<Layout>().root = Some(root.to_owned());
}

/// Take the widths the profile at `root` keeps, for a window that leaves no
/// trace of how it was used.
pub fn borrow(root: &Path, cx: &mut App) {
    cx.default_global::<Layout>().kept = read(root);
}

/// What the profile at `root` keeps. Without a readable file every column has
/// its usual width.
fn read(root: &Path) -> Kept {
    let path = root.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), %error, "could not read the window's layout");
            }
            return Kept::default();
        }
    };
    toml::from_str(&text).unwrap_or_else(|error| {
        tracing::warn!(path = %path.display(), %error, "the window's layout is not readable");
        Kept::default()
    })
}

#[derive(Debug, thiserror::Error)]
enum SaveError {
    #[error("could not write the layout as TOML")]
    Encode(#[from] toml::ser::Error),
    #[error(transparent)]
    Write(#[from] ConnectionError),
}

fn write(root: &Path, kept: &Kept) -> Result<(), SaveError> {
    connection::write_private(root, FILE, &toml::to_string_pretty(kept)?)?;
    Ok(())
}

/// Have `column` be `to` wide, or as wide as before the user changed it.
fn set(column: Column, to: Option<f32>, window: &mut Window, cx: &mut App) {
    let room = f32::from(window.viewport_size().width);
    let layout = cx.default_global::<Layout>();
    let key = column.key().to_owned();
    let before = layout.kept.clone();
    if let Some(to) = to {
        let to = to.clamp(column.least(), layout.limit(column, room));
        layout.kept.widths.insert(key, to.round());
    } else {
        layout.kept.widths.remove(&key);
    }
    if layout.kept == before {
        return;
    }
    if let Some(root) = layout.root.clone() {
        let saving = cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let kept = cx.update(|cx| cx.default_global::<Layout>().kept.clone());
            let written = cx
                .background_executor()
                .spawn(async move { write(&root, &kept) });
            if let Err(error) = written.await {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "the window's layout was not saved"
                );
            }
        });
        cx.default_global::<Layout>().saving = Some(saving);
    }
    window.refresh();
}

/// The edge of this column is being dragged.
struct Dragged(Column);

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// `content` in `column`, as wide as the user keeps it.
pub fn column(column: Column, content: impl IntoElement) -> Framed {
    Framed {
        column,
        content: content.into_any_element(),
    }
}

#[derive(IntoElement)]
pub struct Framed {
    column: Column,
    content: AnyElement,
}

impl RenderOnce for Framed {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let column = self.column;
        let layout = cx.default_global::<Layout>();
        let room = f32::from(window.viewport_size().width);
        let width = layout.width(column, room);
        let limit = layout.limit(column, room);
        let folded = column == Column::Sidebar && !layout.sidebar_open;
        let frame = div()
            .relative()
            .flex_none()
            .h_full()
            .w(px(width))
            .child(self.content);
        if folded {
            return frame;
        }
        frame
            .on_drag_move(move |event: &DragMoveEvent<Dragged>, window, cx| {
                if event.drag(cx).0 == column {
                    let to = event.event.position.x - event.bounds.left();
                    set(column, Some(to.into()), window, cx);
                }
            })
            .child(edge(column, width, limit, cx))
    }
}

/// The right edge of `column`: dragged, or moved with the arrow keys; Home
/// and End go as far as it can, and Enter or a double click back to usual.
fn edge(column: Column, width: f32, limit: f32, cx: &App) -> impl IntoElement {
    let c = Colors::of(cx);
    let title = column.title();
    let label = match column {
        Column::Sidebar => "Sidebar width".to_owned(),
        _ => format!("{title} list width"),
    };
    resize_handle(("edge", column as usize), Axis::Horizontal)
        .inside(HandleEdge::Trailing)
        .on_drag(Dragged(column), move |_, _, _, cx| {
            cx.new(|_| Dragged(column))
        })
        .with_appearance(Rc::new(move |handle, _, _| {
            let line = div().flex_none().w(px(1.)).h_full();
            let color = if handle.is_active() {
                c.accent
            } else {
                c.border_subtle
            };
            Some(line.bg(color).into_any_element())
        }))
        .debug_selector(move || format!("edge:{title}"))
        .role(Role::Splitter)
        .aria_label(label)
        .aria_orientation(Orientation::Vertical)
        .aria_numeric_value(width.into())
        .aria_min_numeric_value(column.least().into())
        .aria_max_numeric_value(limit.into())
        .tab_index(0)
        .focus_visible(move |edge| edge.bg(c.accent))
        .on_double_click(move |_, window, cx| set(column, None, window, cx))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let step = if event.keystroke.modifiers.shift {
                STEP * 5.
            } else {
                STEP
            };
            let to = match event.keystroke.key.as_str() {
                "left" => Some(width - step),
                "right" => Some(width + step),
                "home" => Some(column.least()),
                "end" => Some(limit),
                "enter" => None,
                _ => return,
            };
            set(column, to, window, cx);
            cx.stop_propagation();
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTS: [Column; 5] = [
        Column::Chat,
        Column::Agents,
        Column::Memory,
        Column::Files,
        Column::Settings,
    ];

    #[test]
    fn a_page_keeps_its_room_beside_the_widest_columns() {
        let mut layout = Layout::default();
        for column in LISTS.into_iter().chain([Column::Sidebar]) {
            let widest = column.most() * 2.;
            layout.kept.widths.insert(column.key().to_owned(), widest);
        }
        for open in [true, false] {
            layout.sidebar_open = open;
            for window in [720., 900., 1280., 2560.] {
                let sidebar = layout.width(Column::Sidebar, window);
                for list in LISTS {
                    let page = window - sidebar - layout.width(list, window);
                    assert!(page >= PAGE, "{list:?} at {window} leaves {page}");
                }
            }
        }
    }

    #[test]
    fn the_widths_are_read_back_and_a_damaged_file_is_passed_over() {
        let root = tempfile::tempdir().unwrap();
        let mut kept = Kept::default();
        kept.widths.insert(Column::Files.key().to_owned(), 333.);
        // One of a later version stays harmless.
        kept.widths.insert("another".to_owned(), 1.);
        write(root.path(), &kept).unwrap();
        assert_eq!(read(root.path()), kept);
        let file = root.path().join(FILE);
        std::fs::write(&file, "widths = 3").unwrap();
        assert_eq!(read(root.path()), Kept::default());
        std::fs::write(&file, "[widths]\nfiles = nan").unwrap();
        let layout = Layout {
            kept: read(root.path()),
            ..Layout::default()
        };
        assert_eq!(layout.width(Column::Files, 1280.), Column::Files.usual());
    }
}
