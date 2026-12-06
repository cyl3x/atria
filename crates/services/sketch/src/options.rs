//! The drawing options: a user's preferences, read once from the runtime table
//! `[atria.sketch]` of `settings.toml`.

use toml::{Table, Value};

use crate::text::layout::{FontSpec, Slant};
use crate::tool::{Tool, ToolMap};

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
    pub(crate) tools: ToolMap<ToolOptions>,
    /// The font of texts.
    pub(crate) font: FontSpec,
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
        let tools = ToolMap::from_fn(|tool| {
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
            font: FontSpec::default(),
        }
    }
}

impl Options {
    /// The options of `tool`.
    pub(crate) fn tool(&self, tool: Tool) -> &ToolOptions {
        self.tools.get(tool)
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
        let reading = Reader {
            path: "atria.sketch",
        };
        if let Some(size) = reading.number(table, "stroke-size", 1.0, 1000.0) {
            options.stroke_size = size;
            for tool in Tool::ALL {
                if !matches!(tool, Tool::Text | Tool::Eraser) {
                    options.tools.get_mut(tool).size = size;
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
                    options.tools.get_mut(tool).filled = fill;
                }
            }
        }
        options.cursor_visible = reading.boolean(table, "cursor-visible");
        for tool in Tool::ALL {
            reading.tool(table, options.tools.get_mut(tool), Scope::Shared(tool));
        }
        if let Some(Value::Table(tools)) = table.get("tools") {
            for (name, value) in tools {
                let (Some(tool), Value::Table(own)) = (Tool::from_name(name), value) else {
                    reading.warn(&format!("tools.{name}"), "is not a tool's table");
                    continue;
                };
                let slot = options.tools.get_mut(tool);
                let reading = Reader {
                    path: "atria.sketch.tools",
                };
                reading.tool(own, slot, Scope::Own);
                if tool == Tool::Text {
                    reading.font(own, &mut options.font);
                }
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

/// A TOML number as a finite float.
fn as_number(value: &Value) -> Option<f64> {
    #[expect(clippy::cast_precision_loss, reason = "a setting is far below 2^52")]
    let number = match value {
        Value::Integer(number) => *number as f64,
        Value::Float(number) => *number,
        _ => return None,
    };
    number.is_finite().then_some(number)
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
        let number = as_number(value).filter(|number| (min..=max).contains(number));
        if number.is_none() {
            self.warn(key, &format!("is not a number from {min} to {max}"));
        }
        number
    }

    fn boolean(&self, table: &Table, key: &str) -> Option<bool> {
        let value = table.get(key)?;
        let flag = value.as_bool();
        if flag.is_none() {
            self.warn(key, "is not true or false");
        }
        flag
    }

    fn string(&self, table: &Table, key: &str) -> Option<String> {
        let value = table.get(key)?;
        let text = value.as_str().map(str::to_owned);
        if text.is_none() {
            self.warn(key, "is not a string");
        }
        text
    }

    fn stops(&self, table: &Table, key: &str, min: f64, max: f64) -> Option<Vec<f64>> {
        let value = table.get(key)?;
        let Some(list) = value.as_array() else {
            self.warn(key, "is not a list");
            return None;
        };
        let mut stops = Vec::new();
        for item in list {
            match as_number(item).filter(|number| (min..=max).contains(number)) {
                Some(number) => stops.push(number),
                None => self.warn(
                    key,
                    &format!("has a stop that is not a number from {min} to {max}"),
                ),
            }
        }
        Some(stops)
    }

    /// The font keys of the text tool: `font-family` (a CSS list), `font-weight` (1 to 1000),
    /// `font-style` and `font-features`, a table of four-letter tags and values.
    fn font(&self, table: &Table, font: &mut FontSpec) {
        if let Some(families) = self.string(table, "font-family") {
            if families.trim().is_empty() {
                self.warn("font-family", "is empty");
            } else {
                font.families = families;
            }
        }
        if let Some(weight) = self.number(table, "font-weight", 1.0, 1000.0) {
            #[expect(clippy::cast_possible_truncation, reason = "1 to 1000")]
            {
                font.weight = weight as f32;
            }
        }
        if let Some(style) = self.string(table, "font-style") {
            match style.as_str() {
                "normal" => font.slant = Slant::Normal,
                "italic" => font.slant = Slant::Italic,
                "oblique" => font.slant = Slant::Oblique,
                _ => self.warn("font-style", "is not normal, italic or oblique"),
            }
        }
        match table.get("font-features") {
            None => {}
            Some(Value::Table(features)) => {
                font.features.clear();
                for (tag, value) in features {
                    let valid = tag.len() == 4 && tag.bytes().all(|b| (0x20..0x7f).contains(&b));
                    match value.as_integer().and_then(|v| u16::try_from(v).ok()) {
                        Some(value) if valid => font.features.push((tag.clone(), value)),
                        _ => self.warn("font-features", "has an entry that is not a four-letter tag and a value from 0 to 65535"),
                    }
                }
            }
            Some(_) => self.warn("font-features", "is not a table"),
        }
    }

    /// The keys one tool takes; the shared keys are those that don't name a starting value.
    fn tool(&self, table: &Table, tool: &mut ToolOptions, scope: Scope) {
        // the text has its own size range and step, which the shared keys leave alone
        if scope != Scope::Shared(Tool::Text) {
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
            if let Some(held) =
                self.stops(table, "size-stops", tool.size_range.0, tool.size_range.1)
            {
                tool.size_stops = held;
            }
        }
        if let Some(step) = self.number(table, "opacity-step", 0.001, 1.0) {
            tool.opacity_step = step;
        }
        if let Some(step) = self.number(table, "roundness-step", 0.001, 1.0) {
            tool.roundness_step = step;
        }
        if let Some(held) = self.stops(table, "opacity-stops", MIN_OPACITY, 1.0) {
            tool.opacity_stops = held;
        }
        if let Some(held) = self.stops(table, "roundness-stops", 0.0, 1.0) {
            tool.roundness_stops = held;
        }
        if scope == Scope::Own {
            if let Some(size) = self.number(table, "size", 1.0, 1000.0) {
                tool.size = size;
            }
            if let Some(opacity) = self.number(table, "opacity", MIN_OPACITY, 1.0) {
                tool.opacity = opacity;
            }
            if let Some(roundness) = self.number(table, "roundness", 0.0, 1.0) {
                tool.roundness = roundness;
            }
            if let Some(filled) = self.boolean(table, "filled") {
                tool.filled = filled;
            }
            if let Some(visible) = self.boolean(table, "cursor-visible") {
                tool.cursor_visible = Some(visible);
            }
        }
        tool.size = tool.size.clamp(tool.size_range.0, tool.size_range.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Options {
        Options::from_settings(&text.parse().expect("toml"))
    }

    #[test]
    fn the_defaults_are_the_tools_own() {
        let options = Options::default();
        assert_eq!(options.tool(Tool::Eraser).size, 10.0);
        assert_eq!(options.tool(Tool::Text).size, 16.0);
        assert_eq!(options.tool(Tool::Text).size_range, (8.0, 500.0));
        assert_eq!(options.tool(Tool::Line).roundness, 0.5);
        assert_eq!(options.tool(Tool::Pen).roundness, 1.0);
        assert!(!options.cursor_visible(Tool::Pen) && !options.cursor_visible(Tool::Arrow));
        assert!(options.cursor_visible(Tool::Line));
        assert_eq!(read(""), options);
    }

    #[test]
    fn keys_set_every_tool_and_a_tools_table_sets_one() {
        let options = read(
            r#"
            stroke-size = 8
            default-tool = "arrow"
            remember-last-tool = false
            default-fill-shapes = true
            size-max = 50
            size-step = 2
            opacity-step = 0.05
            size-stops = [10, 20]
            [tools.rectangle]
            size = 12
            roundness = 0.3
            cursor-visible = false
            [tools.text]
            size-step = 1
            "#,
        );
        assert_eq!(options.default_tool, Tool::Arrow);
        assert!(!options.remember_last_tool);
        assert_eq!(options.tool(Tool::Line).size, 8.0);
        assert_eq!(
            options.tool(Tool::Eraser).size,
            10.0,
            "the eraser keeps its own size"
        );
        assert!(options.tool(Tool::Triangle).filled && options.tool(Tool::Ellipse).filled);
        assert_eq!(options.tool(Tool::Line).size_range, (1.0, 50.0));
        assert_eq!(options.tool(Tool::Line).size_step, 2.0);
        assert_eq!(options.tool(Tool::Text).size_step, 1.0);
        assert_eq!(
            options.tool(Tool::Text).size_range,
            (8.0, 500.0),
            "the text keeps its own range"
        );
        assert_eq!(options.tool(Tool::Line).size_stops, [10.0, 20.0]);
        let rectangle = options.tool(Tool::Rectangle);
        assert_eq!((rectangle.size, rectangle.roundness), (12.0, 0.3));
        assert!(!options.cursor_visible(Tool::Rectangle));
    }

    #[test]
    fn the_text_tool_takes_a_font() {
        let options = read(
            r#"
            [tools.text]
            font-family = "Inter, sans-serif"
            font-weight = 600
            font-style = "italic"
            font-features = { zero = 1, ss01 = 1, bad = 1 }
            [tools.line]
            font-family = "Mono"
            "#,
        );
        assert_eq!(options.font.families, "Inter, sans-serif");
        assert_eq!(options.font.weight, 600.0);
        assert_eq!(options.font.slant, Slant::Italic);
        assert_eq!(options.font.features.len(), 2);
        let bad = read(
            "[tools.text]\nfont-family = \" \"\nfont-weight = 5000\nfont-style = \"wide\"\nfont-features = 3",
        );
        assert_eq!(bad.font, FontSpec::default());
    }

    #[test]
    fn bad_values_keep_the_defaults() {
        let options = read(
            r#"
            stroke-size = "big"
            default-tool = "brush"
            size-min = 90
            size-max = 10
            opacity-step = 5
            size-stops = [500, "x", 7]
            [tools]
            lasso = { size = 3 }
            pen = 4
            [tools.line]
            roundness = 2
            opacity = 0
            "#,
        );
        let default = Options::default();
        assert_eq!(options.stroke_size, 5.0);
        assert_eq!(options.default_tool, Tool::Pen);
        assert_eq!(options.tool(Tool::Line).size_range, (1.0, 100.0));
        assert_eq!(options.tool(Tool::Line).opacity_step, 0.01);
        assert_eq!(options.tool(Tool::Line).size_stops, [7.0]);
        assert_eq!(
            options.tool(Tool::Line).roundness,
            default.tool(Tool::Line).roundness
        );
        assert_eq!(options.tool(Tool::Line).opacity, 1.0);
    }
}
