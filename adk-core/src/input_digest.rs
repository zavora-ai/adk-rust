//! The canonical form an input digest hashes, streamed into SHA-256.
//!
//! [`crate::receipt`] documents the format. Everything here writes bytes straight into the
//! hash through one small buffer: no JSON tree or string of the request is built, so a digest
//! costs a pass over the request and no allocation that grows with it.
//!
//! The typed writers name every field of what they write, so a field added to a request type
//! does not compile until its place in the digest is decided: a new optional field is left out
//! while unset, which keeps the digest of every earlier request.

use serde_json::{Number, Value};
use sha2::{Digest, Sha256};

use crate::{
    BlobResourceContents, Content, EmbeddedResource, FileDataPart, FunctionResponseData,
    GenerateContentConfig, InlineDataPart, LlmRequest, Part, TextResourceContents,
};

/// Bytes collected before they are hashed; a block-wise hash is slow on tiny updates.
const BUFFER_BYTES: usize = 4 * 1024;

/// The digest of `request`, as [`Receipt::digest_request`](crate::Receipt::digest_request)
/// returns it.
pub(crate) fn digest_request(request: &LlmRequest) -> String {
    let mut out = InputHasher::new();
    out.head(request);
    out.end_line();
    for content in &request.contents {
        out.content(content);
        out.end_line();
    }
    if let Some(previous) = &request.previous_response_id {
        let mut object = out.object();
        object.member("previousResponseId").string(previous);
        object.end();
        out.end_line();
    }
    out.finish()
}

/// The digest of `body` as an input of one line.
pub(crate) fn digest_json(body: &Value) -> String {
    let mut out = InputHasher::new();
    out.value(body);
    out.end_line();
    out.finish()
}

/// `sha256:<hex>` of `bytes`, the form media takes inside a canonical line.
pub(crate) fn sha256_digest(bytes: &[u8]) -> String {
    let mut digest = String::with_capacity(7 + 64);
    digest.push_str("sha256:");
    push_hex(&Sha256::digest(bytes), &mut digest);
    digest
}

fn push_hex(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0xf)] as char);
    }
}

/// A SHA-256 over canonical lines.
struct InputHasher {
    sha: Sha256,
    buffer: Vec<u8>,
}

impl InputHasher {
    fn new() -> Self {
        Self { sha: Sha256::new(), buffer: Vec::with_capacity(BUFFER_BYTES) }
    }

    fn finish(mut self) -> String {
        self.sha.update(&self.buffer);
        let mut digest = String::with_capacity(crate::Receipt::DIGEST_PREFIX.len() + 64);
        digest.push_str(crate::Receipt::DIGEST_PREFIX);
        push_hex(&self.sha.finalize(), &mut digest);
        digest
    }

    fn raw(&mut self, bytes: &[u8]) {
        if self.buffer.len() + bytes.len() > BUFFER_BYTES {
            self.sha.update(&self.buffer);
            self.buffer.clear();
            if bytes.len() >= BUFFER_BYTES {
                self.sha.update(bytes);
                return;
            }
        }
        self.buffer.extend_from_slice(bytes);
    }

    /// Ends a line. A canonical line holds no raw newline — strings escape it — so where each
    /// line ends is never ambiguous.
    fn end_line(&mut self) {
        self.raw(b"\n");
    }

    fn string(&mut self, text: &str) {
        self.raw(b"\"");
        let bytes = text.as_bytes();
        let mut written = 0;
        for (index, byte) in bytes.iter().enumerate() {
            let escape: &[u8] = match byte {
                b'"' => b"\\\"",
                b'\\' => b"\\\\",
                b'\n' => b"\\n",
                b'\r' => b"\\r",
                b'\t' => b"\\t",
                0x08 => b"\\b",
                0x0c => b"\\f",
                0x00..=0x1f => b"",
                _ => continue,
            };
            self.raw(&bytes[written..index]);
            if escape.is_empty() {
                self.raw(format!("\\u{byte:04x}").as_bytes());
            } else {
                self.raw(escape);
            }
            written = index + 1;
        }
        self.raw(&bytes[written..]);
        self.raw(b"\"");
    }

    fn number(&mut self, number: &Number) {
        if let Some(integer) = number.as_u64() {
            self.unsigned(integer);
        } else if let Some(integer) = number.as_i64() {
            self.signed(integer);
        } else if let Some(double) = number.as_f64() {
            self.double(double);
        } else {
            // Only serde_json's `arbitrary_precision` holds a number no double can.
            self.raw(number.to_string().as_bytes());
        }
    }

    fn signed(&mut self, integer: i64) {
        if integer < 0 {
            self.raw(b"-");
        }
        self.unsigned(integer.unsigned_abs());
    }

    fn unsigned(&mut self, mut integer: u64) {
        let mut digits = [0_u8; 20];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (integer % 10) as u8;
            integer /= 10;
            if integer == 0 {
                break;
            }
        }
        self.raw(&digits[at..]);
    }

    /// Writes an integral value of the 64-bit ranges as that integer, so `1` and `1.0` are one
    /// number, and any other by its bits: a decimal form would tie the digest to the
    /// shortest-digits printer of one library version.
    fn double(&mut self, double: f64) {
        const I64_MIN: f64 = i64::MIN as f64;
        const U64_END: f64 = 18_446_744_073_709_551_616.0;
        if !double.is_finite() {
            self.raw(b"null");
        } else if double.fract() == 0.0 && (0.0..U64_END).contains(&double) {
            self.unsigned(double as u64);
        } else if double.fract() == 0.0 && (I64_MIN..0.0).contains(&double) {
            self.signed(double as i64);
        } else {
            self.raw(format!("0x{:016x}", double.to_bits()).as_bytes());
        }
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::Null => self.raw(b"null"),
            Value::Bool(true) => self.raw(b"true"),
            Value::Bool(false) => self.raw(b"false"),
            Value::Number(number) => self.number(number),
            Value::String(text) => self.string(text),
            Value::Array(items) => self.array(items, Self::value),
            Value::Object(map) => self.map(map),
        }
    }

    fn map(&mut self, map: &serde_json::Map<String, Value>) {
        // serde_json's `preserve_order`, which any crate of a build can turn on, keeps
        // insertion order.
        if map.keys().is_sorted() {
            self.members(map.iter());
        } else {
            let mut members: Vec<(&String, &Value)> = map.iter().collect();
            members.sort_unstable_by_key(|(key, _)| *key);
            self.members(members.into_iter());
        }
    }

    fn members<'v>(&mut self, members: impl Iterator<Item = (&'v String, &'v Value)>) {
        self.raw(b"{");
        for (index, (key, value)) in members.enumerate() {
            if index > 0 {
                self.raw(b",");
            }
            self.string(key);
            self.raw(b":");
            self.value(value);
        }
        self.raw(b"}");
    }

    fn array<T>(&mut self, items: &[T], mut write: impl FnMut(&mut Self, &T)) {
        self.raw(b"[");
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                self.raw(b",");
            }
            write(self, item);
        }
        self.raw(b"]");
    }

    fn media(&mut self, bytes: &[u8]) {
        let digest = sha256_digest(bytes);
        self.string(&digest);
    }

    fn object(&mut self) -> Object<'_> {
        self.raw(b"{");
        Object { out: self, last: "" }
    }

    fn head(&mut self, request: &LlmRequest) {
        // The contents and the previous response id are lines of their own.
        let LlmRequest { model, contents: _, config, tools, previous_response_id: _ } = request;
        let mut object = self.object();
        if let Some(config) = config {
            object.member("config").config(config);
        }
        object.member("model").string(model);
        if !tools.is_empty() {
            let out = object.member("tools");
            out.raw(b"[");
            for (index, (name, declaration)) in tools.iter().enumerate() {
                if index > 0 {
                    out.raw(b",");
                }
                let mut tool = out.object();
                tool.member("declaration").value(declaration);
                tool.member("name").string(name);
                tool.end();
            }
            out.raw(b"]");
        }
        object.end();
    }

    fn config(&mut self, config: &GenerateContentConfig) {
        let GenerateContentConfig {
            temperature,
            top_p,
            top_k,
            frequency_penalty,
            presence_penalty,
            max_output_tokens,
            seed,
            top_logprobs,
            stop_sequences,
            response_schema,
            response_modalities,
            cached_content,
            effort,
            extensions,
        } = config;
        let mut object = self.object();
        object.text("cached_content", cached_content.as_deref());
        object.text("effort", effort.map(|effort| effort.as_str()));
        if !extensions.is_empty() {
            object.member("extensions").map(extensions);
        }
        object.double("frequency_penalty", *frequency_penalty);
        object.integer("max_output_tokens", *max_output_tokens);
        object.double("presence_penalty", *presence_penalty);
        if let Some(modalities) = response_modalities {
            object.member("response_modalities").array(modalities, |out, text| out.string(text));
        }
        object.json("response_schema", response_schema.as_ref());
        object.integer("seed", *seed);
        if !stop_sequences.is_empty() {
            object.member("stop_sequences").array(stop_sequences, |out, text| out.string(text));
        }
        object.double("temperature", *temperature);
        object.integer("top_k", *top_k);
        object.integer("top_logprobs", *top_logprobs);
        object.double("top_p", *top_p);
        object.end();
    }

    fn content(&mut self, content: &Content) {
        let Content { role, parts } = content;
        let mut object = self.object();
        object.member("parts").array(parts, Self::part);
        object.member("role").string(role);
        object.end();
    }

    fn part(&mut self, part: &Part) {
        let mut object = self.object();
        match part {
            Part::Thinking { thinking, signature } => {
                object.text("signature", signature.as_deref());
                object.member("thinking").string(thinking);
            }
            Part::Text { text } => object.member("text").string(text),
            Part::InlineData { mime_type, data, uri, annotations } => {
                object.json("annotations", annotations.as_ref());
                object.member("data").media(data);
                object.member("mime_type").string(mime_type);
                object.text("uri", uri.as_deref());
            }
            Part::FileData { mime_type, file_uri, annotations } => {
                object.json("annotations", annotations.as_ref());
                object.member("file_uri").string(file_uri);
                object.member("mime_type").string(mime_type);
            }
            Part::FunctionCall { name, args, id, thought_signature } => {
                object.member("args").value(args);
                object.text("id", id.as_deref());
                object.member("name").string(name);
                object.text("thought_signature", thought_signature.as_deref());
            }
            Part::FunctionResponse { function_response, id, annotations } => {
                object.json("annotations", annotations.as_ref());
                object.member("functionResponse").function_response(function_response);
                object.text("id", id.as_deref());
            }
            Part::ServerToolCall { server_tool_call } => {
                object.member("server_tool_call").value(server_tool_call);
            }
            Part::ServerToolResponse { server_tool_response } => {
                object.member("server_tool_response").value(server_tool_response);
            }
            Part::EmbeddedResource { resource } => object.member("resource").resource(resource),
        }
        object.end();
    }

    fn function_response(&mut self, response: &FunctionResponseData) {
        let FunctionResponseData { name, response, inline_data, file_data } = response;
        let mut object = self.object();
        if !file_data.is_empty() {
            object.member("file_data").array(file_data, |out, file| {
                let FileDataPart { mime_type, file_uri, annotations } = file;
                let mut object = out.object();
                object.json("annotations", annotations.as_ref());
                object.member("file_uri").string(file_uri);
                object.member("mime_type").string(mime_type);
                object.end();
            });
        }
        if !inline_data.is_empty() {
            object.member("inline_data").array(inline_data, |out, inline| {
                let InlineDataPart { mime_type, data, uri, annotations } = inline;
                let mut object = out.object();
                object.json("annotations", annotations.as_ref());
                object.member("data").media(data);
                object.member("mime_type").string(mime_type);
                object.text("uri", uri.as_deref());
                object.end();
            });
        }
        object.member("name").string(name);
        object.member("response").value(response);
        object.end();
    }

    fn resource(&mut self, resource: &EmbeddedResource) {
        let mut object = self.object();
        match resource {
            EmbeddedResource::Text(TextResourceContents { uri, mime_type, text }) => {
                object.text("mime_type", mime_type.as_deref());
                object.member("text").string(text);
                object.member("uri").string(uri);
            }
            EmbeddedResource::Blob(BlobResourceContents { uri, mime_type, data }) => {
                object.member("data").media(data);
                object.text("mime_type", mime_type.as_deref());
                object.member("uri").string(uri);
            }
        }
        object.end();
    }
}

/// An object whose members the caller writes in key order.
struct Object<'a> {
    out: &'a mut InputHasher,
    last: &'static str,
}

impl Object<'_> {
    /// Starts the member `key`, whose value the caller writes next.
    fn member(&mut self, key: &'static str) -> &mut InputHasher {
        debug_assert!(self.last < key, "canonical members are sorted: {} then {key}", self.last);
        if !self.last.is_empty() {
            self.out.raw(b",");
        }
        self.last = key;
        self.out.raw(b"\"");
        self.out.raw(key.as_bytes());
        self.out.raw(b"\":");
        self.out
    }

    fn text(&mut self, key: &'static str, text: Option<&str>) {
        if let Some(text) = text {
            self.member(key).string(text);
        }
    }

    /// A free-form JSON member. `null` counts as unset: an optional field that holds it is
    /// `None` once stored and read back.
    fn json(&mut self, key: &'static str, value: Option<&Value>) {
        if let Some(value) = value.filter(|value| !value.is_null()) {
            self.member(key).value(value);
        }
    }

    fn integer(&mut self, key: &'static str, integer: Option<impl Into<i64>>) {
        if let Some(integer) = integer {
            self.member(key).signed(integer.into());
        }
    }

    fn double(&mut self, key: &'static str, float: Option<f32>) {
        if let Some(float) = float {
            self.member(key).double(f64::from(float));
        }
    }

    fn end(self) {
        self.out.raw(b"}");
    }
}
