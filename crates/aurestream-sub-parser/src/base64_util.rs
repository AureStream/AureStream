use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine;

const STANDARD_INDIFFERENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

const URL_SAFE_INDIFFERENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Decode Base64 accepting standard or URL-safe alphabets, padded or unpadded,
/// ignoring internal ASCII whitespace and line breaks.
pub(crate) fn decode_base64_flexible(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Err("empty base64 input".to_owned());
    }

    STANDARD_INDIFFERENT
        .decode(&cleaned)
        .or_else(|_| URL_SAFE_INDIFFERENT.decode(&cleaned))
        .map_err(|err| format!("invalid base64 payload: {err}"))
}

/// Decode Base64 payload to UTF-8 string.
pub(crate) fn decode_base64_utf8(input: &str) -> Result<String, String> {
    let bytes = decode_base64_flexible(input)?;
    String::from_utf8(bytes).map_err(|err| format!("base64 payload is not valid UTF-8: {err}"))
}

/// Auto-detect whether a subscription payload is Base64-encoded.
/// Only treats the input as Base64 if it does NOT already contain `://`
/// and decodes to valid UTF-8 containing `://`.
pub(crate) fn maybe_decode_subscription_payload(raw: &str) -> String {
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return trimmed.to_owned();
    }

    if let Ok(decoded) = decode_base64_utf8(trimmed) {
        if decoded.contains("://") {
            return decoded;
        }
    }

    trimmed.to_owned()
}
