use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use mlua::{Lua, Table, Value};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Method, Response};
use tokio::runtime::Runtime;

/// Errors returned by the Lua bindings.
#[derive(Debug, thiserror::Error)]
enum Error {
    /// Errors while creating the shared runtime or HTTP client.
    #[error("{0}")]
    Init(String),
    /// Errors from reqwest.
    #[error(transparent)]
    Reqwest(#[from] reqwest::Error),
    /// Errors from file and stream I/O.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Errors from Lua value conversion.
    #[error(transparent)]
    Lua(#[from] mlua::Error),
    /// Errors from JSON serialization.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Invalid arguments supplied from Lua.
    #[error("{0}")]
    Invalid(String),
}

/// Converts internal errors directly into Lua errors.
impl From<Error> for mlua::Error {
    /// Preserves Lua errors and wraps all other errors as external errors.
    fn from(err: Error) -> Self {
        match err {
            Error::Lua(err) => err,
            err => mlua::Error::external(err),
        }
    }
}

/// Shared Tokio runtime and reqwest client.
struct Context {
    /// Runtime used to drive reqwest futures.
    runtime: Runtime,
    /// Client used for all requests.
    client: Client,
}

/// Global lazily initialized request context.
static CONTEXT: OnceLock<Result<Context, String>> = OnceLock::new();

/// Request options parsed from a Lua table.
#[derive(Default)]
struct Options {
    /// Extra request headers.
    headers: Vec<(String, String)>,
    /// Query parameters appended to the URL.
    query: Vec<(String, String)>,
    /// Request timeout in seconds.
    timeout: Option<Duration>,
    /// Request body.
    payload: Option<Payload>,
}

/// Supported request body types.
enum Payload {
    /// Raw bytes from a Lua string.
    Bytes(Vec<u8>),
    /// JSON body converted from a Lua value.
    Json(serde_json::Value),
    /// URL-encoded form body.
    Form(Vec<(String, String)>),
    /// Multipart form body, including file uploads.
    Multipart(Form),
}

/// Response metadata captured before consuming the response body.
struct ResponseMeta {
    /// HTTP status code.
    status: u16,
    /// Whether the status code is successful.
    ok: bool,
    /// Final response URL after redirects.
    url: String,
    /// Response headers.
    headers: HeaderMap,
}

/// Returns the shared runtime and HTTP client.
fn context() -> Result<&'static Context, Error> {
    CONTEXT
        .get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|err| format!("failed to build runtime: {err}"))?;
            let client = Client::builder()
                .build()
                .map_err(|err| format!("failed to build client: {err}"))?;
            Ok(Context { runtime, client })
        })
        .as_ref()
        .map_err(|err| Error::Init(err.clone()))
}

/// Converts a Lua scalar or string to UTF-8 text.
fn value_to_text(value: &Value) -> Result<String, Error> {
    match value {
        Value::String(value) => Ok(value.to_str()?.to_string()),
        Value::Integer(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Boolean(value) => Ok(value.to_string()),
        other => Err(Error::Invalid(format!(
            "expected string, got {}",
            other.type_name()
        ))),
    }
}

/// Converts a Lua string or scalar to raw bytes.
fn value_to_bytes(value: &Value) -> Result<Vec<u8>, Error> {
    match value {
        Value::String(value) => Ok(value.as_bytes().to_vec()),
        Value::Integer(_) | Value::Number(_) | Value::Boolean(_) => {
            Ok(value_to_text(value)?.into_bytes())
        }
        other => Err(Error::Invalid(format!(
            "expected string or bytes, got {}",
            other.type_name()
        ))),
    }
}

/// Converts a flat Lua table into string key-value pairs.
fn table_pairs(table: &Table) -> Result<Vec<(String, String)>, Error> {
    let mut pairs = Vec::new();
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair?;
        pairs.push((value_to_text(&key)?, value_to_text(&value)?));
    }
    Ok(pairs)
}

/// Converts a Lua value into a JSON value.
fn lua_to_json(value: Value) -> Result<serde_json::Value, Error> {
    match value {
        Value::Nil => Ok(serde_json::Value::Null),
        Value::Boolean(value) => Ok(serde_json::Value::Bool(value)),
        Value::Integer(value) => Ok(serde_json::Value::Number(value.into())),
        Value::Number(value) => serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| Error::Invalid(format!("invalid JSON number: {value}"))),
        Value::String(value) => Ok(serde_json::Value::String(value.to_str()?.to_string())),
        Value::Table(table) => table_to_json(table),
        other => Err(Error::Invalid(format!(
            "cannot serialize {} to JSON",
            other.type_name()
        ))),
    }
}

/// Converts a Lua table into a JSON array or object.
fn table_to_json(table: Table) -> Result<serde_json::Value, Error> {
    let entries = table
        .pairs::<Value, Value>()
        .collect::<mlua::Result<Vec<_>>>()?;
    if entries.is_empty() {
        return Ok(serde_json::Value::Object(serde_json::Map::new()));
    }
    let len = table.raw_len();
    let is_array = entries.len() == len
        && entries
            .iter()
            .all(|(key, _)| matches!(key, Value::Integer(index) if *index >= 1));
    if is_array {
        let mut items = Vec::with_capacity(len);
        for value in table.sequence_values::<Value>() {
            items.push(lua_to_json(value?)?);
        }
        Ok(serde_json::Value::Array(items))
    } else {
        let mut map = serde_json::Map::new();
        for (key, value) in entries {
            map.insert(value_to_text(&key)?, lua_to_json(value)?);
        }
        Ok(serde_json::Value::Object(map))
    }
}

/// Converts a JSON value into a Lua value.
fn json_to_lua(lua: &Lua, value: serde_json::Value) -> mlua::Result<Value> {
    Ok(match value {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(value) => Value::Boolean(value),
        serde_json::Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Value::Integer(value)
            } else if let Some(value) = value.as_u64() {
                match i64::try_from(value) {
                    Ok(value) => Value::Integer(value),
                    Err(_) => Value::Number(value as f64),
                }
            } else {
                match value.as_f64() {
                    Some(value) => Value::Number(value),
                    None => {
                        return Err(mlua::Error::runtime("invalid JSON number"));
                    }
                }
            }
        }
        serde_json::Value::String(value) => Value::String(lua.create_string(value)?),
        serde_json::Value::Array(items) => {
            let table = lua.create_table()?;
            for (index, item) in items.into_iter().enumerate() {
                table.set(index + 1, json_to_lua(lua, item)?)?;
            }
            Value::Table(table)
        }
        serde_json::Value::Object(map) => {
            let table = lua.create_table()?;
            for (key, value) in map {
                table.set(key, json_to_lua(lua, value)?)?;
            }
            Value::Table(table)
        }
    })
}

/// Builds one multipart part from a Lua table.
fn build_part(part: &Table) -> Result<Part, Error> {
    let file = part.get::<Option<String>>("file")?;
    let (bytes, default_mime) = if let Some(path) = &file {
        (std::fs::read(path)?, None)
    } else if let Some(value) = part.get::<Option<Value>>("value")? {
        (value_to_bytes(&value)?, None)
    } else if let Some(value) = part.get::<Option<Value>>("json")? {
        (
            serde_json::to_vec(&lua_to_json(value)?)?,
            Some("application/json"),
        )
    } else {
        return Err(Error::Invalid(
            "multipart part requires file, value or json".to_string(),
        ));
    };
    let mut builder = Part::bytes(bytes);
    let filename = match part.get::<Option<String>>("filename")? {
        Some(filename) => Some(filename),
        None => file
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned()),
    };
    if let Some(filename) = filename {
        builder = builder.file_name(filename);
    }
    let mime = match part.get::<Option<String>>("content_type")? {
        Some(mime) => Some(mime),
        None => default_mime.map(str::to_string),
    };
    if let Some(mime) = mime {
        builder = builder.mime_str(&mime)?;
    }
    Ok(builder)
}

/// Builds a multipart form from a Lua array of part tables.
fn build_multipart(parts: Table) -> Result<Form, Error> {
    let mut form = Form::new();
    for part in parts.sequence_values::<Table>() {
        let part = part?;
        let name = part.get::<String>("name")?;
        form = form.part(name, build_part(&part)?);
    }
    Ok(form)
}

/// Parses request options from an optional Lua table.
fn parse_options(opts: Option<Table>) -> Result<Options, Error> {
    let mut options = Options::default();
    let Some(table) = opts else {
        return Ok(options);
    };
    if let Some(headers) = table.get::<Option<Table>>("headers")? {
        options.headers = table_pairs(&headers)?;
    }
    if let Some(query) = table.get::<Option<Table>>("query")? {
        options.query = table_pairs(&query)?;
    }
    if let Some(timeout) = table.get::<Option<f64>>("timeout")? {
        options.timeout = Some(
            Duration::try_from_secs_f64(timeout)
                .map_err(|_| Error::Invalid(format!("invalid timeout in seconds: {timeout}")))?,
        );
    }
    let body = table.get::<Option<Value>>("body")?;
    let json = table.get::<Option<Value>>("json")?;
    let form = table.get::<Option<Table>>("form")?;
    let multipart = table.get::<Option<Table>>("multipart")?;
    let payload_count = [
        body.is_some(),
        json.is_some(),
        form.is_some(),
        multipart.is_some(),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    if payload_count > 1 {
        return Err(Error::Invalid(
            "only one of body, json, form or multipart may be set".to_string(),
        ));
    }
    if let Some(body) = body {
        options.payload = Some(Payload::Bytes(value_to_bytes(&body)?));
    } else if let Some(json) = json {
        options.payload = Some(Payload::Json(lua_to_json(json)?));
    } else if let Some(form) = form {
        options.payload = Some(Payload::Form(table_pairs(&form)?));
    } else if let Some(multipart) = multipart {
        options.payload = Some(Payload::Multipart(build_multipart(multipart)?));
    }
    Ok(options)
}

/// Applies parsed options to a reqwest request builder.
fn apply_options(
    mut builder: reqwest::RequestBuilder,
    options: Options,
) -> Result<reqwest::RequestBuilder, Error> {
    if !options.headers.is_empty() {
        let mut headers = HeaderMap::new();
        for (name, value) in options.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|err| Error::Invalid(format!("invalid header name: {err}")))?;
            let value = HeaderValue::from_bytes(value.as_bytes())
                .map_err(|err| Error::Invalid(format!("invalid header value: {err}")))?;
            headers.append(name, value);
        }
        builder = builder.headers(headers);
    }
    if !options.query.is_empty() {
        builder = builder.query(&options.query);
    }
    if let Some(timeout) = options.timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(payload) = options.payload {
        builder = match payload {
            Payload::Bytes(bytes) => builder.body(bytes),
            Payload::Json(json) => builder.json(&json),
            Payload::Form(form) => builder.form(&form),
            Payload::Multipart(form) => builder.multipart(form),
        };
    }
    Ok(builder)
}

/// Converts response headers into a Lua table.
fn headers_to_lua(lua: &Lua, headers: &HeaderMap) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (name, value) in headers {
        let key = name.as_str();
        let value = String::from_utf8_lossy(value.as_bytes());
        let value = match table.get::<Option<String>>(key)? {
            Some(existing) => format!("{existing}, {value}"),
            None => value.into_owned(),
        };
        table.set(key, value)?;
    }
    Ok(table)
}

/// Captures status, URL and headers from a response.
impl ResponseMeta {
    /// Extracts metadata before the response body is consumed.
    fn from_response(response: &Response) -> Self {
        Self {
            status: response.status().as_u16(),
            ok: response.status().is_success(),
            url: response.url().to_string(),
            headers: response.headers().clone(),
        }
    }

    /// Converts the response metadata and body into a Lua table.
    fn to_lua(&self, lua: &Lua, body: &[u8]) -> mlua::Result<Table> {
        let table = lua.create_table()?;
        table.set("status", self.status)?;
        table.set("ok", self.ok)?;
        table.set("url", self.url.as_str())?;
        table.set("headers", headers_to_lua(lua, &self.headers)?)?;
        table.set("body", lua.create_string(body)?)?;
        let is_json = self
            .headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("json"));
        if is_json && let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
            table.set("json", json_to_lua(lua, value)?)?;
        }
        Ok(table)
    }
}

/// Executes a request and returns the response as a Lua table.
fn execute(lua: &Lua, method: Method, url: &str, opts: Option<Table>) -> Result<Table, Error> {
    let context = context()?;
    let options = parse_options(opts)?;
    let builder = apply_options(context.client.request(method, url), options)?;
    let response = context.runtime.block_on(async { builder.send().await })?;
    let meta = ResponseMeta::from_response(&response);
    let body = context.runtime.block_on(async { response.bytes().await })?;
    meta.to_lua(lua, &body).map_err(Into::into)
}

/// Sends an HTTP request with a method and URL.
fn request(lua: &Lua, (method, url, opts): (String, String, Option<Table>)) -> mlua::Result<Table> {
    let method = method
        .parse::<Method>()
        .map_err(|err| Error::Invalid(err.to_string()))?;
    execute(lua, method, &url, opts).map_err(Into::into)
}

/// Sends an HTTP GET request.
fn get(lua: &Lua, (url, opts): (String, Option<Table>)) -> mlua::Result<Table> {
    execute(lua, Method::GET, &url, opts).map_err(Into::into)
}

/// Sends an HTTP POST request.
fn post(lua: &Lua, (url, opts): (String, Option<Table>)) -> mlua::Result<Table> {
    execute(lua, Method::POST, &url, opts).map_err(Into::into)
}

/// Sends an HTTP PUT request.
fn put(lua: &Lua, (url, opts): (String, Option<Table>)) -> mlua::Result<Table> {
    execute(lua, Method::PUT, &url, opts).map_err(Into::into)
}

/// Sends an HTTP DELETE request.
fn delete(lua: &Lua, (url, opts): (String, Option<Table>)) -> mlua::Result<Table> {
    execute(lua, Method::DELETE, &url, opts).map_err(Into::into)
}

/// Sends an HTTP PATCH request.
fn patch(lua: &Lua, (url, opts): (String, Option<Table>)) -> mlua::Result<Table> {
    execute(lua, Method::PATCH, &url, opts).map_err(Into::into)
}

/// Sends an HTTP HEAD request.
fn head(lua: &Lua, (url, opts): (String, Option<Table>)) -> mlua::Result<Table> {
    execute(lua, Method::HEAD, &url, opts).map_err(Into::into)
}

/// Registers the Lua module exports.
#[mlua::lua_module]
fn lua_reqwest(lua: &Lua) -> mlua::Result<Table> {
    let exports = lua.create_table()?;
    exports.set("request", lua.create_function(request)?)?;
    exports.set("get", lua.create_function(get)?)?;
    exports.set("post", lua.create_function(post)?)?;
    exports.set("put", lua.create_function(put)?)?;
    exports.set("delete", lua.create_function(delete)?)?;
    exports.set("patch", lua.create_function(patch)?)?;
    exports.set("head", lua.create_function(head)?)?;
    Ok(exports)
}
