//! The drawing options: a user's preferences, read once from the runtime table
//! `[atria.sketch]` of `settings.toml`.

use toml::{Table, Value};

use crate::tool::Tool;

/// What a tool starts with and how its properties step.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOptions {
    /// The tool's starting and default size in logical pixels.
    pub size: f64,
    /// The smallest and largest size.
    pub size_range: (f64, f64),
    /// The size's step per scroll notch.
    pub size_step: f64,
    /// The starting and default opacity, 0.05 to 1.
    pub opacity: f64,
    /// The opacity's step per notch.
    pub opacity_step: f64,
    /// The starting and default roundness, 0 to 1.
    pub roundness: f64,
    /// The roundness' step per notch.
    pub roundness_step: f64,
    /// Whether a shape starts filled; whether a text starts with a background.
    pub filled: bool,
    /// Whether the system cursor shows while this tool is active; `None` is the global option,
    /// else the tool's own default.
    pub cursor_visible: Option<bool>,
    /// Values the size stops at while it is scrolled.
    pub size_stops: Vec<f64>,
    /// Values the opacity stops at.
    pub opacity_stops: Vec<f64>,
    /// Values the roundness stops at.
    pub roundness_stops: Vec<f64>,
}

/// The options of the drawing service.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// The size the tools start with unless they have their own.
    pub stroke_size: f64,
    /// The tool a drawing session starts with.
    pub default_tool: Tool,
    /// Whether a new session keeps the tool the last one ended with.
    pub remember_last_tool: bool,
    /// Whether the triangle, rectangle and ellipse start filled.
    pub default_fill_shapes: bool,
    /// The global cursor option, below a tool's own.
    pub cursor_visible: Option<bool>,
    /// By tool, in the order of [`Tool::ALL`].
    pub tools: [ToolOptions; 9],
}

pub(crate) const MIN_OPACITY: f64 = 0.05;

impl Default for Options {
    fn default() -> Self {
        let stroke_size = 5.0;
        let base = ToolOptions {
            size: stroke_size,
            size_range: (1.0, 100.0),
            size_step: 1.0,
            opacity: 1.0,
            opacity_step: 0.01,
            roundness: 0.0,
            roundness_step: 0.01,
            filled: false,
            cursor_visible: None,
            size_stops: Vec::new(),
            opacity_stops: Vec::new(),
            roundness_stops: Vec::new(),
        };
        let tools = Tool::ALL.map(|tool| {
            let mut options = base.clone();
            match tool {
                Tool::Pen => options.roundness = 1.0,
                Tool::Line => options.roundness = 0.5,
                Tool::Arrow => options.roundness = 0.25,
                Tool::Rectangle => options.roundness = 0.1,
                Tool::Text => {
                    options.size = 16.0;
                    options.size_range = (8.0, 500.0);
                    options.size_step = 0.5;
                    options.roundness = 0.1;
                }
                Tool::Eraser => options.size = 10.0,
                Tool::Triangle | Tool::Ellipse | Tool::Select => {}
            }
            options
        });
        Self {
            stroke_size,
            default_tool: Tool::Pen,
            remember_last_tool: true,
            default_fill_shapes: false,
            cursor_visible: None,
            tools,
        }
    }
}

impl Options {
    /// The options of `tool`.
    pub(crate) fn tool(&self, tool: Tool) -> &ToolOptions {
        &self.tools[tool.index()]
    }

    /// Whether the system cursor shows over the drawing with `tool`.
    pub(crate) fn cursor_visible(&self, tool: Tool) -> bool {
        self.tool(tool)
            .cursor_visible
            .or(self.cursor_visible)
            .unwrap_or(!matches!(tool, Tool::Pen | Tool::Arrow | Tool::Eraser))
    }

    /// The options from the `sketch` table of the runtime's settings; a value that doesn't fit
    /// is logged and left at its default.
    #[must_use]
    pub fn from_settings(table: &Table) -> Self {
        let mut options = Self::default();
        let reading = Reader { path: "atria.sketch" };
        if let Some(size) = reading.number(table, "stroke-size", 1.0, 1000.0) {
            options.stroke_size = size;
            for tool in Tool::ALL {
                if !matches!(tool, Tool::Text | Tool::Eraser) {
                    options.tools[tool.index()].size = size;
                }
            }
        }
        if let Some(name) = reading.string(table, "default-tool") {
            match Tool::from_name(&name) {
                Some(tool) => options.default_tool = tool,
                None => reading.warn("default-tool", "is not a tool"),
            }
        }
        if let Some(keep) = reading.boolean(table, "remember-last-tool") {
            options.remember_last_tool = keep;
        }
        if let Some(fill) = reading.boolean(table, "default-fill-shapes") {
            options.default_fill_shapes = fill;
            for tool in Tool::ALL {
                if tool.fills() {
                    options.tools[tool.index()].filled = fill;
                }
            }
        }
        options.cursor_visible = reading.boolean(table, "cursor-visible");
        for tool in Tool::ALL {
            reading.tool(table, &mut options.tools[tool.index()], Scope::Shared(tool));
        }
        if let Some(Value::Table(tools)) = table.get("tools") {
            for (name, value) in tools {
                let (Some(tool), Value::Table(own)) = (Tool::from_name(name), value) else {
                    reading.warn(&format!("tools.{name}"), "is not a tool's table");
                    continue;
                };
                let slot = &mut options.tools[tool.index()];
                Reader {
                    path: "atria.sketch.tools",
                }
                .tool(own, slot, Scope::Own);
            }
        }
        options
    }
}

/// Whose keys a table holds: every tool's, or one tool's own.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Shared(Tool),
    Own,
}

struct Reader {
    path: &'static str,
}

impl Reader {
    fn warn(&self, key: &str, problem: &str) {
        tracing::warn!("{}.{key} {problem}; the default stays", self.path);
    }

    fn number(&self, table: &Table, key: &str, min: f64, max: f64) -> Option<f64> {
        let value = table.get(key)?;
        let number = match value {
            Value::Integer(number) => Some(*number as f64),
            Value::Float(number) => Some(*number),
            _ => None,
        };
        match number.filter(|number| number.is_finite() && (min..=max).contains(number)) {
            Some(number) => Some(number),
            None => {
                self.warn(key, &format!("is not a number from {min} to {max}"));
                None
            }
        }
    }

    fn boolean(&self, table: &Table, key: &str) -> Option<bool> {
        let value = table.get(key)?;
        match value.as_bool() {
            Some(flag) => Some(flag),
            None => {
                self.warn(key, "is not true or false");
                None
            }
        }
    }

    fn string(&self, table: &Table, key: &str) -> Option<String> {
        let value = table.get(key)?;
        match value.as_str() {
            Some(text) => Some(text.to_owned()),
            None => {
                self.warn(key, "is not a string");
                None
            }
        }
    }

    fn stops(&self, table: &Table, key: &str, min: f64, max: f64) -> Option<Vec<f64>> {
        let value = table.get(key)?;
        let Some(list) = value.as_array() else {
            self.warn(key, "is not a list");
            return None;
        };
        let mut stops = Vec::new();
        for item in list {
            let number = match item {
                Value::Integer(number) => Some(*number as f64),
                Value::Float(number) => Some(*number),
                _ => None,
            };
            match number.filter(|number| number.is_finite() && (min..=max).contains(number)) {
                Some(number) => stops.push(number),
                None => self.warn(key, &format!("has a stop that is not a number from {min} to {max}")),
            }
        }
        Some(stops)
    }

    /// The keys one tool takes; they are also the keys that set every tool.
    fn tool(&self, table: &Table, tool: &mut ToolOptions, scope: Scope) {
        // the text has its own size range and step, which the shared keys leave alone
        let sizes = scope != Scope::Shared(Tool::Text);
        if sizes {
            let (mut low, mut high) = tool.size_range;
            if let Some(min) = self.number(table, "size-min", 1.0, 1000.0) {
                low = min;
            }
            if let Some(max) = self.number(table, "size-max", 1.0, 1000.0) {
                high = max;
            }
            if low <= high {
                tool.size_range = (low, high);
            } else {
                self.warn("size-min", "is above size-max");
            }
            if let Some(step) = self.number(table, "size-step", 0.001, 1000.0) {
                tool.size_step = step;
            }
        }
        if scope == Scope::Own {
            if let Some(size) = self.number(table, "size", 1.0, 1000.0) {
                tool.size = size;
            }
        }
        tool.size = tool.size.clamp(tool.size_range.0, tool.size_range.1);
        if let Some(step) = self.number(table, "opacity-step", 0.001, 1.0) {
            tool.opacity_step = step;
        }
        if let Some(roundness) = self.number(table, "roundness", 0.0, 1.0) {
            tool.roundness = roundness;
        }
        if let Some(step) = self.number(table, "roundness-step", 0.001, 1.0) {
            tool.roundness_step = step;
        }
        if let Some(filled) = self.boolean(table, "filled") {
            tool.filled = filled;
        }
        if let Some(visible) = self.boolean(table, "cursor-visible") {
            tool.cursor_visible = Some(visible);
        }
        if let Some(stops) = self.stops(table, "size-stops", tool.size_range.0, tool.size_range.1) {
            tool.size_stops = stops;
        }
        if let Some(stops) = self.stops(table, "opacity-stops", MIN_OPACITY, 1.0) {
            tool.opacity_stops = stops;
        }
        if let Some(stops) = self.stops(table, "roundness-stops", 0.0, 1.0) {
            tool.roundness_stops = stops;
        }
    }
}
