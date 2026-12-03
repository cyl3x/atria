//! [`Shape`]: a Rust type that has a Slint type, and the [`Declarations`] of the named ones.

use std::borrow::Cow;
use std::hash::{Hash as _, Hasher};
use std::time::Duration;

use super::Value;
use super::value::hash_number;
use crate::{Image, ImageAnswer, Secret};

/// A Rust type that has a Slint type.
///
/// It is written to a global's properties, passed to a callback's arguments and returned as an
/// answer. Derived for structs, unit enums and transparent newtypes (`#[derive(Shape)]`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no Slint type",
    label = "a property, an argument or an answer is a `Shape`",
    note = "derive it (`#[derive(Shape)]`) for a struct, an enum of unit variants or a newtype"
)]
pub trait Shape: Sized + 'static {
    /// Whether it is a struct, which a list of plain values can't hold.
    const IS_STRUCT: bool = false;

    /// The type as Slint writes it: `bool`, `int`, `float`, `string`, `duration`, `image`,
    /// `[T]`, or a declared name.
    fn slint_type() -> Cow<'static, str>;

    /// Adds the declarations of the named types it needs, dependencies first, each once.
    fn declare(_declarations: &mut Declarations) {}

    /// The value a config sees.
    fn to_value(&self) -> Value;

    /// The type from a config's value; `None` when the value isn't one of its type.
    fn from_value(value: &Value) -> Option<Self>;

    /// Feeds the value to `state`, so that equal values feed the same: what the index of a
    /// query's answers hashes. The default feeds the value a config sees.
    fn hash_value(&self, state: &mut dyn Hasher) {
        self.to_value().hash_into(state);
    }

    /// The Slint name of the struct field whose Rust name is `field`; `None` for a field it
    /// doesn't have, or a type that isn't a struct.
    fn slint_field(_field: &str) -> Option<&'static str> {
        None
    }
}

/// The named types a global's file declares, in the order they have to be written: a type comes
/// after the types it uses.
#[derive(Debug, Default, Clone)]
pub struct Declarations {
    names: Vec<Cow<'static, str>>,
    texts: Vec<String>,
    /// The types the file imports instead of declaring: a name and the file that declares it.
    imports: Vec<(String, String)>,
}

impl Declarations {
    /// Whether the type `name` is declared or imported already.
    pub fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|known| known == name)
            || self.imports.iter().any(|(known, _)| known == name)
    }

    /// Notes that the file uses the library's type `name`, declared in the library file `file`:
    /// it is imported, not declared again, and no global exports it.
    pub fn import(&mut self, name: &str, file: &str) {
        if !self.contains(name) {
            self.imports.push((name.to_owned(), file.to_owned()));
        }
    }

    /// Turns the declaration of `name` into an import of it from the library file `file`: the
    /// type is declared by another global's file.
    pub fn import_from(&mut self, name: &str, file: &str) {
        if let Some(at) = self.names.iter().position(|known| known == name) {
            self.names.remove(at);
            self.texts.remove(at);
        }
        if !self.imports.iter().any(|(known, _)| known == name) {
            self.imports.push((name.to_owned(), file.to_owned()));
        }
    }

    /// The imported types, each with the file that declares it.
    pub fn imports(&self) -> &[(String, String)] {
        &self.imports
    }

    /// Adds the declaration `text` of the type `name`, after the ones added so far.
    pub fn push(&mut self, name: impl Into<Cow<'static, str>>, text: String) {
        self.names.push(name.into());
        self.texts.push(text);
    }

    /// The declared names, in order.
    pub fn names(&self) -> &[Cow<'static, str>] {
        &self.names
    }

    /// The declarations in order, each without a trailing newline.
    pub fn texts(&self) -> &[String] {
        &self.texts
    }
}

impl Shape for bool {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("bool")
    }

    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_bool()
    }

    fn hash_value(&self, mut state: &mut dyn Hasher) {
        self.hash(&mut state);
    }
}

impl Shape for String {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("string")
    }

    fn to_value(&self) -> Value {
        Value::String(self.clone())
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }

    fn hash_value(&self, mut state: &mut dyn Hasher) {
        self.hash(&mut state);
    }
}

/// The integer a number holds, `None` when it has a fraction or doesn't fit an `i64`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the range is checked: the number is integral and within i64"
)]
pub(crate) fn integral(number: f64) -> Option<i64> {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    (number.fract() == 0.0 && (-LIMIT..LIMIT).contains(&number)).then_some(number as i64)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a number in Slint is an f64; values past 2^53 round"
)]
fn from_i64(number: i64) -> f64 {
    number as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a number in Slint is an f64; values past 2^53 round"
)]
fn from_u64(number: u64) -> f64 {
    number as f64
}

macro_rules! int_shape {
    ($($ty:ty => $to:expr),* $(,)?) => {$(
        impl Shape for $ty {
            fn slint_type() -> Cow<'static, str> {
                Cow::Borrowed("int")
            }

            fn to_value(&self) -> Value {
                Value::Number($to(*self))
            }

            fn from_value(value: &Value) -> Option<Self> {
                Self::try_from(integral(value.as_number()?)?).ok()
            }

            fn hash_value(&self, mut state: &mut dyn Hasher) {
                self.hash(&mut state);
            }
        }
    )*};
}

int_shape! {
    i32 => f64::from,
    u8 => f64::from,
    u16 => f64::from,
    u32 => f64::from,
    i64 => from_i64,
    u64 => from_u64,
}

impl Shape for f32 {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("float")
    }

    fn to_value(&self) -> Value {
        Value::Number(f64::from(*self))
    }

    fn hash_value(&self, state: &mut dyn Hasher) {
        hash_number(f64::from(*self), state);
    }

    /// A NaN or an infinity isn't one, nor a number past `f32`'s range: a NaN never equals
    /// itself, so a demand or an ask holding one would change at every comparison.
    #[expect(clippy::cast_possible_truncation, reason = "Slint's float is an f32")]
    fn from_value(value: &Value) -> Option<Self> {
        let number = f64::from_value(value)? as Self;
        number.is_finite().then_some(number)
    }
}

impl Shape for f64 {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("float")
    }

    fn to_value(&self) -> Value {
        Value::Number(*self)
    }

    fn hash_value(&self, state: &mut dyn Hasher) {
        hash_number(*self, state);
    }

    /// A NaN or an infinity isn't one: a NaN never equals itself, so a demand or an ask holding
    /// one would change at every comparison.
    fn from_value(value: &Value) -> Option<Self> {
        value.as_number().filter(|number| number.is_finite())
    }
}

impl Shape for Duration {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("duration")
    }

    fn to_value(&self) -> Value {
        Value::Number(self.as_secs_f64() * 1000.0)
    }

    /// A negative or endless duration isn't one.
    fn from_value(value: &Value) -> Option<Self> {
        Self::try_from_secs_f64(value.as_number()? / 1000.0).ok()
    }

    fn hash_value(&self, mut state: &mut dyn Hasher) {
        self.hash(&mut state);
    }
}

impl<T: Shape> Shape for Vec<T> {
    fn slint_type() -> Cow<'static, str> {
        Cow::Owned(format!("[{}]", T::slint_type()))
    }

    fn declare(declarations: &mut Declarations) {
        T::declare(declarations);
    }

    fn to_value(&self) -> Value {
        Value::List(self.iter().map(T::to_value).collect())
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_list()?.iter().map(T::from_value).collect()
    }

    fn hash_value(&self, state: &mut dyn Hasher) {
        state.write_usize(self.len());
        for item in self {
            item.hash_value(state);
        }
    }
}

impl Shape for Secret {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("string")
    }

    /// Empty: a secret only comes from a config, and is never written to a window.
    fn to_value(&self) -> Value {
        Value::String(String::new())
    }

    /// The text is copied once, out of the value; that copy is wiped, the value's isn't.
    fn from_value(value: &Value) -> Option<Self> {
        value.as_str().map(Self::from)
    }
}

impl Shape for Image {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("image")
    }

    fn to_value(&self) -> Value {
        Value::Image(self.0.clone())
    }

    /// Never one: a config doesn't pass an image back.
    fn from_value(_value: &Value) -> Option<Self> {
        None
    }
}

/// A Slint `length`, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Length(pub f64);

impl Length {
    /// The nearest whole pixel; a NaN is 0 and an out-of-range length is the nearest `i32`.
    #[must_use]
    pub fn rounded(self) -> i32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "`as` from float saturates and maps NaN to 0"
        )]
        {
            self.0.round() as i32
        }
    }
}

impl From<i32> for Length {
    fn from(pixels: i32) -> Self {
        Self(f64::from(pixels))
    }
}

impl From<u32> for Length {
    fn from(pixels: u32) -> Self {
        Self(f64::from(pixels))
    }
}

impl Shape for Length {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("length")
    }

    fn declare(_declarations: &mut Declarations) {}

    fn to_value(&self) -> Value {
        Value::Number(self.0)
    }

    fn from_value(value: &Value) -> Option<Self> {
        value
            .as_number()
            .filter(|number| number.is_finite())
            .map(Self)
    }
}

/// A Slint `angle`, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Angle(pub f64);

impl Shape for Angle {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("angle")
    }

    fn to_value(&self) -> Value {
        Value::Number(self.0)
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_number().map(Self)
    }
}

impl Shape for ImageAnswer {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("image")
    }

    fn to_value(&self) -> Value {
        Value::Image(self.picture())
    }

    /// Never one: a config doesn't pass an image back.
    fn from_value(_value: &Value) -> Option<Self> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Picture, Pixels};
    use std::assert_matches;

    #[test]
    fn scalars_round_trip_and_refuse_other_values() {
        assert_eq!(bool::from_value(&true.to_value()), Some(true));
        assert_eq!(
            String::from_value(&"é".to_owned().to_value()),
            Some("é".into())
        );
        assert_eq!(u8::from_value(&200_u8.to_value()), Some(200));
        assert_eq!(u8::from_value(&Value::Number(256.0)), None, "out of range");
        assert_eq!(i32::from_value(&Value::Number(1.5)), None, "a fraction");
        assert_eq!(f64::from_value(&0.25_f64.to_value()), Some(0.25));
        assert_eq!(f32::from_value(&Value::Bool(true)), None);
        let second = Duration::from_millis(1500);
        assert_eq!(second.to_value(), Value::Number(1500.0));
        assert_eq!(Duration::from_value(&second.to_value()), Some(second));
        assert_eq!(Duration::from_value(&Value::Number(-1.0)), None);
    }

    #[test]
    fn a_number_that_isnt_finite_is_refused() {
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let value = Value::Number(number);
            assert_eq!(f64::from_value(&value), None, "{number}");
            assert_eq!(f32::from_value(&value), None, "{number}");
            assert_eq!(i32::from_value(&value), None, "{number}");
            assert_eq!(Duration::from_value(&value), None, "{number}");
        }
        assert_eq!(f32::from_value(&Value::Number(1e300)), None, "past f32");
        let error =
            crate::definition::__private::argument::<f64>("set", 1, "x", &f64::NAN.to_value())
                .err()
                .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("`set` argument 1 (`x`) is a number that isn't finite, not a valid `float`")
        );
    }

    #[test]
    fn equal_values_hash_alike() {
        fn hashed<T: Shape>(value: &T) -> u64 {
            let mut state = std::hash::DefaultHasher::new();
            value.hash_value(&mut state);
            state.finish()
        }
        assert_eq!(hashed(&0.0_f64), hashed(&-0.0_f64));
        assert_eq!(hashed(&0.0_f32), hashed(&-0.0_f32));
        assert_eq!(hashed(&vec![1_u32, 2]), hashed(&vec![1_u32, 2]));
        assert_ne!(hashed(&vec![1_u32, 2]), hashed(&vec![2_u32, 1]));
        assert_eq!(hashed(&"a".to_owned()), hashed(&"a".to_owned()));
        let image = Image(None);
        assert_eq!(
            hashed(&image),
            hashed(&image),
            "the default hashes the value"
        );
    }

    #[test]
    fn a_list_parses_only_when_every_item_does() {
        let list = vec![1_u32, 2, 3];
        assert_eq!(Vec::<u32>::from_value(&list.to_value()), Some(list));
        let mixed = Value::List(vec![Value::Number(1.0), Value::Bool(true)]);
        assert_eq!(Vec::<u32>::from_value(&mixed), None);
        assert_eq!(Vec::<u32>::slint_type(), "[int]");
    }

    #[test]
    fn a_secret_is_never_written_and_an_image_never_read() {
        assert_eq!(
            Secret::from("hunter2").to_value(),
            Value::String(String::new())
        );
        let secret = Secret::from_value(&Value::from("hunter2"));
        assert_eq!(secret.as_ref().map(Secret::expose), Some("hunter2"));
        let picture = Picture::new(Pixels::new(1, 1, &[0; 4]).unwrap());
        let image = Image(Some(picture.clone()));
        assert_eq!(image.to_value(), Value::Image(Some(picture)));
        assert_eq!(Image::from_value(&image.to_value()), None);
        assert_eq!(Image::slint_type(), "image");
        let pixels = Pixels::new(1, 1, &[1; 4]).unwrap();
        let answer = ImageAnswer(Some(pixels));
        assert_eq!(ImageAnswer::slint_type(), "image");
        assert_matches!(answer.to_value(), Value::Image(Some(_)));
        assert_eq!(ImageAnswer::default().to_value(), Value::Image(None));
        assert_eq!(ImageAnswer::from_value(&answer.to_value()), None);
    }

    #[test]
    fn each_type_has_its_slint_type_and_a_number_its_value() {
        assert_eq!(bool::slint_type(), "bool");
        assert_eq!(String::slint_type(), "string");
        assert_eq!(u64::slint_type(), "int");
        assert_eq!(f32::slint_type(), "float");
        assert_eq!(f64::slint_type(), "float");
        assert_eq!(Duration::slint_type(), "duration");
        assert_eq!(Secret::slint_type(), "string");
        assert_eq!(Length::slint_type(), "length");
        assert_eq!(Angle::slint_type(), "angle");
        assert_eq!(i64::from_value(&(-5_i64).to_value()), Some(-5));
        assert_eq!((-5_i64).to_value(), Value::Number(-5.0));
        assert_eq!(7_u64.to_value(), Value::Number(7.0));
        assert_eq!(f32::from_value(&Value::Number(1.5)), Some(1.5));
        assert_eq!(Length::from_value(&Value::Number(3.0)), Some(Length(3.0)));
        assert_eq!(u32::slint_field("any"), None);
    }

    #[test]
    fn a_length_rounds_to_whole_pixels_without_failing() {
        assert_eq!(Length::from(-7_i32), Length(-7.0));
        assert_eq!(Length::from(7_u32), Length(7.0));
        assert_eq!(Length(2.5).rounded(), 3);
        assert_eq!(Length(-2.4).rounded(), -2);
        assert_eq!(Length(f64::NAN).rounded(), 0);
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(Length::from_value(&Value::Number(number)), None);
        }
        assert_eq!(Length(1e20).rounded(), i32::MAX);
        assert_eq!(Length(f64::NEG_INFINITY).rounded(), i32::MIN);
    }

    #[test]
    fn different_values_hash_differently() {
        fn hashed<T: Shape>(value: &T) -> u64 {
            let mut state = std::hash::DefaultHasher::new();
            value.hash_value(&mut state);
            state.finish()
        }
        assert_ne!(hashed(&true), hashed(&false));
        assert_ne!(hashed(&"a".to_owned()), hashed(&"b".to_owned()));
        assert_ne!(hashed(&1.0_f32), hashed(&2.0_f32));
        assert_ne!(hashed(&1.0_f64), hashed(&2.0_f64));
        assert_ne!(
            hashed(&Duration::from_secs(1)),
            hashed(&Duration::from_secs(2))
        );
        assert_ne!(hashed(&Length(1.0)), hashed(&Length(2.0)));
    }

    #[test]
    fn a_type_declared_elsewhere_is_imported_once_and_the_others_stay() {
        let mut declarations = Declarations::default();
        declarations.push("A", "struct A {}".into());
        declarations.push("B", "struct B {}".into());
        declarations.import_from("A", "a.slint");
        declarations.import_from("A", "a.slint");
        assert_eq!(declarations.names(), ["B"]);
        assert_eq!(declarations.texts(), ["struct B {}"]);
        assert_eq!(
            declarations.imports(),
            [("A".to_owned(), "a.slint".to_owned())]
        );
    }
}
