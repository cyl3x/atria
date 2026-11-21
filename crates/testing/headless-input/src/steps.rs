//! The step grammar: a flat argument list turned into steps, checked completely before any input
//! is sent. Key names are checked by the caller's keymap; the output layout is checked later,
//! once the compositor has reported it.

use std::iter::Peekable;
use std::slice::Iter;
use std::str::FromStr;
use std::time::Duration;

use atria_headless_input::Button;

use crate::Error;

/// The grammar, for error messages.
pub(crate) const GRAMMAR: &str = "press KEY, release KEY, key KEY, move X Y, click [BUTTON], \
                                  down [BUTTON], up [BUTTON], scroll N, sleep SECONDS";

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    Press(String),
    Release(String),
    /// A press and its release.
    Key(String),
    /// Logical coordinates in the output layout, as `swaymsg -t get_outputs` reports them.
    Move {
        x: i32,
        y: i32,
    },
    /// A press and its release.
    Click(Button),
    Down(Button),
    Up(Button),
    /// Wheel steps on the vertical axis, positive is down.
    Scroll(i32),
    Sleep(Duration),
}

type Arguments<'a> = Peekable<Iter<'a, String>>;

/// Parses the arguments into steps, checking key names with `check_key`.
pub(crate) fn parse(
    arguments: &[String],
    check_key: impl Fn(&str) -> Result<(), atria_headless_input::Error>,
) -> Result<Vec<Step>, Error> {
    let mut arguments = arguments.iter().peekable();
    let mut steps = Vec::new();
    while let Some(word) = arguments.next() {
        let step = match word.as_str() {
            "press" => Step::Press(key(&mut arguments, "press", &check_key)?),
            "release" => Step::Release(key(&mut arguments, "release", &check_key)?),
            "key" => Step::Key(key(&mut arguments, "key", &check_key)?),
            "move" => Step::Move {
                x: number(&mut arguments, "move", "X Y")?,
                y: number(&mut arguments, "move", "Y")?,
            },
            "click" => Step::Click(button(&mut arguments)),
            "down" => Step::Down(button(&mut arguments)),
            "up" => Step::Up(button(&mut arguments)),
            "scroll" => Step::Scroll(number(&mut arguments, "scroll", "N")?),
            "sleep" => {
                let value = operand(&mut arguments, "sleep", "SECONDS")?;
                let seconds = parse_number("sleep", value)?;
                Step::Sleep(Duration::try_from_secs_f64(seconds).map_err(|source| {
                    Error::InvalidNumber {
                        step: "sleep",
                        value: value.to_owned(),
                        source: source.into(),
                    }
                })?)
            }
            _ => return Err(Error::UnknownStep { word: word.clone() }),
        };
        steps.push(step);
    }
    if steps.is_empty() {
        return Err(Error::NoSteps);
    }
    Ok(steps)
}

fn key(
    arguments: &mut Arguments<'_>,
    step: &'static str,
    check_key: &impl Fn(&str) -> Result<(), atria_headless_input::Error>,
) -> Result<String, Error> {
    let name = operand(arguments, step, "KEY")?;
    check_key(name)?;
    Ok(name.to_owned())
}

fn operand<'a>(
    arguments: &mut Arguments<'a>,
    step: &'static str,
    operand: &'static str,
) -> Result<&'a str, Error> {
    arguments
        .next()
        .map(String::as_str)
        .ok_or(Error::MissingOperand { step, operand })
}

fn number<T>(
    arguments: &mut Arguments<'_>,
    step: &'static str,
    name: &'static str,
) -> Result<T, Error>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    parse_number(step, operand(arguments, step, name)?)
}

fn parse_number<T>(step: &'static str, value: &str) -> Result<T, Error>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    value
        .parse()
        .map_err(|source: T::Err| Error::InvalidNumber {
            step,
            value: value.to_owned(),
            source: source.into(),
        })
}

/// The optional button operand; without one, the left button.
fn button(arguments: &mut Arguments<'_>) -> Button {
    let button = match arguments.peek().map(|word| word.as_str()) {
        Some("left") => Button::Left,
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => return Button::Left,
    };
    arguments.next();
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// A keymap with two keys, `a` and `Alt_L`.
    fn fake_check(name: &str) -> Result<(), atria_headless_input::Error> {
        match name {
            "a" | "Alt_L" => Ok(()),
            _ => Err(atria_headless_input::Error::UnknownKeysym {
                name: name.to_owned(),
            }),
        }
    }

    fn parse_line(line: &str) -> Result<Vec<Step>, Error> {
        parse(&words(line), fake_check)
    }

    #[test]
    fn parses_every_step() {
        let steps = parse_line(
            "press Alt_L key a move 10 -20 click click right down middle up \
             scroll -3 sleep 0.25 release Alt_L",
        )
        .unwrap();
        assert_eq!(
            steps,
            [
                Step::Press("Alt_L".into()),
                Step::Key("a".into()),
                Step::Move { x: 10, y: -20 },
                Step::Click(Button::Left),
                Step::Click(Button::Right),
                Step::Down(Button::Middle),
                Step::Up(Button::Left),
                Step::Scroll(-3),
                Step::Sleep(Duration::from_millis(250)),
                Step::Release("Alt_L".into()),
            ]
        );
    }

    #[test]
    fn rejects_bad_scripts() {
        assert!(matches!(parse_line(""), Err(Error::NoSteps)));
        assert!(matches!(parse_line("tap a"), Err(Error::UnknownStep { word }) if word == "tap"));
        assert!(matches!(
            parse_line("key"),
            Err(Error::MissingOperand { step: "key", .. })
        ));
        assert!(matches!(
            parse_line("move 10"),
            Err(Error::MissingOperand { step: "move", .. })
        ));
        assert!(matches!(
            parse_line("move 10 y"),
            Err(Error::InvalidNumber { step: "move", .. })
        ));
        assert!(matches!(
            parse_line("scroll 1.5"),
            Err(Error::InvalidNumber { step: "scroll", .. })
        ));
        assert!(matches!(
            parse_line("sleep -1"),
            Err(Error::InvalidNumber { step: "sleep", .. })
        ));
        assert!(matches!(
            parse_line("sleep NaN"),
            Err(Error::InvalidNumber { step: "sleep", .. })
        ));
        assert!(matches!(
            parse_line("key b"),
            Err(Error::Input(
                atria_headless_input::Error::UnknownKeysym { .. }
            ))
        ));
        // a button name is only an operand right after a button step
        assert!(matches!(
            parse_line("key a left"),
            Err(Error::UnknownStep { .. })
        ));
    }
}
