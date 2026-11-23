use boa_engine::object::{FunctionObjectBuilder, IntegrityLevel, JsObject, ObjectInitializer};
use boa_engine::property::{Attribute, PropertyDescriptor};
use boa_engine::string::CodePoint;
use boa_engine::{Context, JsArgs, JsNativeError, JsResult, JsValue, NativeFunction, js_string};
use runx_contracts::javascript_worker::WorkerApi;
use url::Url;

pub(super) fn install(
    context: &mut Context,
    input_bytes: usize,
    output_bytes: usize,
) -> JsResult<()> {
    disable_randomness(context)?;
    install_runx_api(context, input_bytes, output_bytes)
}

fn disable_randomness(context: &mut Context) -> JsResult<()> {
    let unavailable = FunctionObjectBuilder::new(
        context.realm(),
        NativeFunction::from_fn_ptr(random_unavailable),
    )
    .name(js_string!("random"))
    .build();
    context
        .intrinsics()
        .objects()
        .math()
        .define_property_or_throw(
            js_string!("random"),
            PropertyDescriptor::builder()
                .value(unavailable)
                .writable(false)
                .enumerable(false)
                .configurable(false),
            context,
        )?;
    Ok(())
}

fn install_runx_api(
    context: &mut Context,
    input_bytes: usize,
    output_bytes: usize,
) -> JsResult<()> {
    let parse_url =
        FunctionObjectBuilder::new(context.realm(), NativeFunction::from_fn_ptr(parse_url))
            .name(js_string!(WorkerApi::ParseUrl.name()))
            .length(1)
            .build();
    freeze(&parse_url, context)?;
    let parse_data = FunctionObjectBuilder::new(
        context.realm(),
        NativeFunction::from_copy_closure_with_captures(parse_data, (input_bytes, output_bytes)),
    )
    .name(js_string!(WorkerApi::ParseData.name()))
    .length(2)
    .build();
    freeze(&parse_data, context)?;
    let sha256 = FunctionObjectBuilder::new(
        context.realm(),
        NativeFunction::from_copy_closure_with_captures(sha256, input_bytes),
    )
    .name(js_string!(WorkerApi::Sha256.name()))
    .length(1)
    .build();
    freeze(&sha256, context)?;

    let runx = ObjectInitializer::new(context)
        .property(
            js_string!(WorkerApi::ParseUrl.name()),
            parse_url,
            Attribute::default(),
        )
        .property(
            js_string!(WorkerApi::ParseData.name()),
            parse_data,
            Attribute::default(),
        )
        .property(
            js_string!(WorkerApi::Sha256.name()),
            sha256,
            Attribute::default(),
        )
        .build();
    freeze(&runx, context)?;
    context.register_global_property(js_string!("Runx"), runx, Attribute::default())
}

fn parse_data(
    _this: &JsValue,
    arguments: &[JsValue],
    limits: &(usize, usize),
    context: &mut Context,
) -> JsResult<JsValue> {
    let source = arguments
        .get_or_undefined(0)
        .as_string()
        .ok_or_else(|| {
            JsNativeError::typ().with_message("Runx.parseData requires a source string")
        })?
        .to_std_string()
        .map_err(|_| JsNativeError::typ().with_message("Runx.parseData requires valid Unicode"))?;
    let format = arguments
        .get_or_undefined(1)
        .as_string()
        .ok_or_else(|| {
            JsNativeError::typ().with_message("Runx.parseData requires json, yaml or toml")
        })?
        .to_std_string()
        .map_err(|_| {
            JsNativeError::typ().with_message("Runx.parseData requires a valid format string")
        })?;
    // Source may be constructed by the module rather than supplied as input.
    if source.len() > limits.0 {
        return Err(JsNativeError::range()
            .with_message("Runx.parseData source exceeds its byte budget")
            .into());
    }
    let value = runx_parser::data::decode_data(&source, &format, limits.1)
        .map_err(|error| JsNativeError::typ().with_message(error.to_string()))?;
    super::validation::validate_input(&value, limits.1)
        .map_err(|error| JsNativeError::typ().with_message(error.to_string()))?;
    JsValue::from_json(&value, context)
}

/// SHA-256 of a string's UTF-8 bytes, as lowercase hex. A lone surrogate,
/// which UTF-8 has no bytes for, is written as the three bytes its code point
/// would take (WTF-8), as a module that encodes code point by code point
/// writes it: so the digest a module took in JavaScript before this helper
/// is the one it takes now, for every string within the invocation's input
/// budget, past which it's refused.
fn sha256(
    _this: &JsValue,
    arguments: &[JsValue],
    input_bytes: &usize,
    _context: &mut Context,
) -> JsResult<JsValue> {
    let text = arguments
        .get_or_undefined(0)
        .as_string()
        .ok_or_else(|| JsNativeError::typ().with_message("Runx.sha256 requires a string"))?;
    let mut bytes = Vec::with_capacity(text.len());
    for point in text.code_points() {
        match point {
            CodePoint::Unicode(character) => {
                bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            }
            CodePoint::UnpairedSurrogate(unit) => bytes.extend_from_slice(&[
                0xe0 | (unit >> 12) as u8,
                0x80 | ((unit >> 6) & 0x3f) as u8,
                0x80 | (unit & 0x3f) as u8,
            ]),
        }
        // A string may be built by the module rather than supplied as input.
        if bytes.len() > *input_bytes {
            return Err(JsNativeError::range()
                .with_message("Runx.sha256 text exceeds its byte budget")
                .into());
        }
    }
    Ok(js_string!(runx_contracts::digest::sha256_hex(&bytes)).into())
}

fn random_unavailable(
    _this: &JsValue,
    _arguments: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    Err(JsNativeError::typ()
        .with_message("Math.random is unavailable in deterministic modules")
        .into())
}

fn freeze(object: &JsObject, context: &mut Context) -> JsResult<()> {
    if object.set_integrity_level(IntegrityLevel::Frozen, context)? {
        return Ok(());
    }
    Err(JsNativeError::error()
        .with_message("failed to freeze the runx deterministic API")
        .into())
}

fn parse_url(_this: &JsValue, arguments: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let input = arguments
        .get_or_undefined(0)
        .to_string(context)?
        .to_std_string_escaped();
    let url = Url::parse(&input).map_err(|error| {
        JsNativeError::typ()
            .with_message(format!("Runx.parseUrl requires an absolute URL: {error}"))
    })?;
    let hostname = url
        .host()
        .map_or_else(String::new, |hostname| hostname.to_string());
    let value = serde_json::json!({
        "href": url.as_str(),
        "origin": url.origin().ascii_serialization(),
        "protocol": format!("{}:", url.scheme()),
        "hostname": hostname,
        "username": url.username(),
        "password": url.password().unwrap_or_default(),
    });
    JsValue::from_json(&value, context)
}
