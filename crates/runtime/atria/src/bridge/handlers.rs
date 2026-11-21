//! The IPC handlers of a window: its public callbacks as [`Handler`]s, and the text arguments of a
//! call as the values of their parameters.

use atria_ipc::{ErrorCode, Handler, Parameter, Refusal};
use i_slint_compiler::langtype::{Function, Type};
use slint_interpreter::Value;

/// A handler's return value as text: empty for none.
pub(super) fn text(value: Value) -> String {
    match value {
        Value::String(text) => text.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        // `EventResult.accept` answers `accept`
        Value::EnumerationValue(_, variant) => variant,
        _ => String::new(),
    }
}

/// What a handler's parameter of type `ty` (see [`type_name`]) takes, in words.
fn describe_handler_type(ty: &str) -> &str {
    match ty {
        "int" => "a whole number",
        "float" => "a number",
        "bool" => "true or false",
        _ => "text",
    }
}

/// `function`, the callback `name` of the window `window`, as a handler.
pub(super) fn handler(name: &str, window: &str, function: &Function) -> Handler {
    let parameters = function
        .args
        .iter()
        .enumerate()
        .map(|(place, ty)| Parameter {
            name: function
                .arg_names
                .get(place)
                .filter(|name| !name.is_empty())
                .map(ToString::to_string),
            ty: type_name(ty),
        })
        .collect();
    Handler {
        name: name.into(),
        parameters,
        returns: (function.return_type != Type::Void).then(|| type_name(&function.return_type)),
        window: window.into(),
    }
}

/// The name of a handler's parameter or return type: the ones a call converts are `string`,
/// `int`, `float`, and `bool`; any other is Slint's own name for it.
fn type_name(ty: &Type) -> String {
    match ty {
        Type::String => "string".into(),
        Type::Int32 => "int".into(),
        Type::Float32 => "float".into(),
        Type::Bool => "bool".into(),
        other => other.to_string(),
    }
}

/// The text arguments of an IPC call as the values of a handler's parameters: text, numbers,
/// and `true` or `false`. The interpreter checks neither their number nor their types, and
/// panics on a mismatch.
pub(super) fn arguments(handler: &Handler, args: &[String]) -> Result<Vec<Value>, Refusal> {
    let name = &handler.name;
    // the usage is written only for a call that needs it
    let wrong = |message: String| {
        Refusal::new(ErrorCode::BadArguments, message)
            .hint(format!("usage: atria msg call {}", handler.usage()))
    };
    if handler.parameters.len() != args.len() {
        let plural = if handler.parameters.len() == 1 {
            ""
        } else {
            "s"
        };
        return Err(wrong(format!(
            "`{name}` takes {} argument{plural}, not {}",
            handler.parameters.len(),
            args.len()
        )));
    }
    (1..)
        .zip(handler.parameters.iter().zip(args))
        .map(|(place, (parameter, arg))| {
            let value = match parameter.ty.as_str() {
                "string" => Some(Value::String(arg.as_str().into())),
                "int" => arg.parse::<i32>().ok().map(|n| Value::Number(f64::from(n))),
                "float" => arg
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(Value::Number),
                "bool" => arg.parse::<bool>().ok().map(Value::Bool),
                other => {
                    return Err(wrong(format!(
                        "`{name}` takes a {other} as argument {place}, which a call can't pass"
                    )));
                }
            };
            value.ok_or_else(|| {
                let which = match &parameter.name {
                    Some(parameter) => format!("`{parameter}`"),
                    None => place.to_string(),
                };
                wrong(format!(
                    "argument {which} of `{name}` must be {}, not {arg:?}",
                    describe_handler_type(&parameter.ty)
                ))
            })
        })
        .collect()
}
