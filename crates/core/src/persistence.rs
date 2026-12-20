use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;
use zeroize::Zeroizing;

/// Confidential intent saved before issuing a remote activation. A restart cannot
/// establish whether its request ran, so automatic activation replay is forbidden.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingActivation {
    pub license_key: Option<String>,
    pub started_at: f64,
}
impl std::fmt::Debug for PendingActivation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingActivation([redacted])")
    }
}
impl Drop for PendingActivation {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.license_key.zeroize();
    }
}

/// One atomic secure-storage record. Never put this record in preferences or logs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub version: u32,
    pub activation: Option<Activation>,
    pub status: Status,
    pub last_validated_at: Option<f64>,
    pub grace_period_expires_at: Option<f64>,
    pub last_refresh_failure: Option<Failure>,
    pub pending_deactivation: bool,
    #[serde(default)]
    pub observed_at: Option<f64>,
    #[serde(default)]
    pub next_refresh_at: Option<f64>,
    #[serde(default)]
    pub pending_activation: Option<PendingActivation>,
    #[serde(default)]
    pub last_operation_failure: Option<Failure>,
}
impl Default for Record {
    fn default() -> Self {
        Self {
            version: 2,
            activation: None,
            status: Status::Unlicensed,
            last_validated_at: None,
            grace_period_expires_at: None,
            last_refresh_failure: None,
            pending_deactivation: false,
            observed_at: None,
            next_refresh_at: None,
            pending_activation: None,
            last_operation_failure: None,
        }
    }
}

pub(crate) struct RecordAccess<'a> {
    pub status: Status,
    pending_deactivation: bool,
    pub expires_at: Option<f64>,
    pub last_validated_at: Option<f64>,
    pub grace_period_expires_at: Option<f64>,
    pub last_refresh_failure: Option<&'a Failure>,
}

impl RecordAccess<'_> {
    pub fn effective_status(&self, now: f64) -> Status {
        if valid_time(now).is_err() {
            return Status::Invalid;
        }
        if self.pending_deactivation {
            return Status::Deactivated;
        }
        if !self.status.is_licensed() {
            return self.status;
        }
        if self.last_validated_at.is_some_and(|t| t > now + 1.0) {
            return Status::Invalid;
        }
        if self.expires_at.is_some_and(|t| t <= now) {
            return Status::Expired;
        }
        if self.status == Status::GracePeriod
            && self.grace_period_expires_at.is_some_and(|t| t <= now)
        {
            return Status::Invalid;
        }
        self.status
    }
}

impl Record {
    /// Encode a persistence effect as bounded, zeroized UTF-8 JSON.
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>, Failure> {
        let mut bytes = Zeroizing::new(Vec::new());
        write_stored_json(self, &mut *bytes)?;
        Ok(bytes)
    }

    pub fn validated(mut self) -> Result<Self, Failure> {
        if !matches!(self.version, 1 | 2) {
            return Err(Failure::new(ErrorCode::UnsupportedVersion));
        }
        if let Some(a) = self.activation.take() {
            self.activation = Some(a.normalized()?);
        }
        if let Some(attempt) = &mut self.pending_activation {
            valid_time(attempt.started_at)?;
            attempt.license_key = attempt
                .license_key
                .take()
                .map(required_license_key)
                .transpose()
                .map_err(|_| Failure::new(ErrorCode::InvalidData))?;
            if self.pending_deactivation {
                return Err(Failure::new(ErrorCode::InvalidData));
            }
        }
        for t in [
            self.last_validated_at,
            self.grace_period_expires_at,
            self.observed_at,
            self.next_refresh_at,
        ]
        .into_iter()
        .flatten()
        {
            valid_time(t)?;
        }
        if (self.status.is_licensed() && self.activation.is_none())
            || (self.status == Status::GracePeriod && self.grace_period_expires_at.is_none())
            || (self.status != Status::GracePeriod && self.grace_period_expires_at.is_some())
            || (self.pending_deactivation
                && (self.activation.is_none() || self.status != Status::Deactivated))
        {
            return Err(Failure::new(ErrorCode::InvalidData));
        }
        // Upgrade values in memory; initialization never replaces stored bytes.
        self.version = 2;
        self.observed_at = self.observed_at.or(self.last_validated_at);
        if self.pending_deactivation && self.last_operation_failure.is_none() {
            // Older first-release journals inherited the last validation's deadline.
            // A saved failure, however, owns its own release retry deadline.
            self.next_refresh_at = None;
        }
        Ok(self)
    }
    pub fn effective_status(&self, now: f64) -> Status {
        self.access().effective_status(now)
    }
    pub(crate) fn access(&self) -> RecordAccess<'_> {
        RecordAccess {
            status: self.status,
            pending_deactivation: self.pending_deactivation,
            expires_at: self.activation.as_ref().and_then(|a| a.expires_at),
            last_validated_at: self.last_validated_at,
            grace_period_expires_at: self.grace_period_expires_at,
            last_refresh_failure: self.last_refresh_failure.as_ref(),
        }
    }
}

/// Decode bytes returned by a host's storage. Only an absent host value is an
/// empty store. Arrays retain their unsupported-schema error during restore.
pub fn decode_stored_record(bytes: &[u8]) -> Result<Value, Failure> {
    // Swift custom stores could already supply UTF-16 or UTF-32 JSON via
    // Foundation. Both bridges accept these encodings and write UTF-8.
    let value = match bytes {
        [0xef, 0xbb, 0xbf, rest @ ..] => parse_stored_json(rest),
        [0xff, 0xfe, 0, 0, rest @ ..] => decode_utf32(rest, u32::from_le_bytes),
        [0, 0, 0xfe, 0xff, rest @ ..] => decode_utf32(rest, u32::from_be_bytes),
        [0xff, 0xfe, rest @ ..] => decode_utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => decode_utf16(rest, u16::from_be_bytes),
        [_, 0, 0, 0, ..] => decode_utf32(bytes, u32::from_le_bytes),
        [0, 0, 0, _, ..] => decode_utf32(bytes, u32::from_be_bytes),
        [_, 0, ..] => decode_utf16(bytes, u16::from_le_bytes),
        [0, _, ..] => decode_utf16(bytes, u16::from_be_bytes),
        _ => parse_stored_json(bytes),
    }?;
    if !matches!(value, Value::Object(_) | Value::Array(_)) {
        return Err(Failure::new(ErrorCode::StorageFailure));
    }
    // Legacy hosts normalized JSON before sending it under the command limit.
    // Count the compact UTF-8 representation without retaining a serialized copy.
    write_stored_json(&value, io::sink())?;
    Ok(value)
}

fn write_stored_json(value: &impl Serialize, destination: impl io::Write) -> Result<(), Failure> {
    let output = RecordWriter {
        destination,
        remaining: MAX_BYTES,
    };
    serde_json::to_writer(output, value).map_err(|_| Failure::new(ErrorCode::InvalidData))
}

struct RecordWriter<W> {
    destination: W,
    remaining: usize,
}

impl<W: io::Write> io::Write for RecordWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let written = self.destination.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.destination.flush()
    }
}

fn parse_stored_json(bytes: &[u8]) -> Result<Value, Failure> {
    serde_json::from_slice(bytes).map_err(|_| Failure::new(ErrorCode::StorageFailure))
}

fn decode_utf16(bytes: &[u8], read: fn([u8; 2]) -> u16) -> Result<Value, Failure> {
    let (units, tail) = bytes.as_chunks::<2>();
    if !tail.is_empty() {
        return Err(Failure::new(ErrorCode::StorageFailure));
    }
    let text = char::decode_utf16(units.iter().copied().map(read))
        .collect::<Result<String, _>>()
        .map_err(|_| Failure::new(ErrorCode::StorageFailure))?;
    parse_stored_json(Zeroizing::new(text).as_bytes())
}

fn decode_utf32(bytes: &[u8], read: fn([u8; 4]) -> u32) -> Result<Value, Failure> {
    let (units, tail) = bytes.as_chunks::<4>();
    if !tail.is_empty() {
        return Err(Failure::new(ErrorCode::StorageFailure));
    }
    let text = units
        .iter()
        .copied()
        .map(read)
        .map(char::from_u32)
        .collect::<Option<String>>()
        .ok_or_else(|| Failure::new(ErrorCode::StorageFailure))?;
    parse_stored_json(Zeroizing::new(text).as_bytes())
}

/// Restore the canonical record only. Unsupported schemas never replace stored bytes.
pub fn restore(value: Option<Value>) -> Result<Record, Failure> {
    let Some(value) = value else {
        return Ok(Record::default());
    };
    if !matches!(value.get("version").and_then(Value::as_u64), Some(1 | 2)) {
        return Err(Failure::new(ErrorCode::UnsupportedVersion));
    }
    serde_json::from_value::<Record>(value)
        .map_err(|_| Failure::new(ErrorCode::InvalidData))?
        .validated()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistence_encoding_matches_compact_json_and_restores_the_record() {
        let record = Record {
            pending_activation: Some(PendingActivation {
                license_key: Some("fixture-\"-é".into()),
                started_at: 1_000.0,
            }),
            observed_at: Some(1_000.0),
            ..Record::default()
        };
        let bytes = record.encode().unwrap();
        assert_eq!(bytes.as_slice(), serde_json::to_vec(&record).unwrap());
        assert_eq!(
            restore(Some(decode_stored_record(&bytes).unwrap())),
            Ok(record)
        );
    }

    #[test]
    fn encoding_and_decoding_share_the_inclusive_serialized_byte_budget() {
        let mut record = Record {
            pending_activation: Some(PendingActivation {
                license_key: Some(String::new()),
                started_at: 1_000.0,
            }),
            ..Record::default()
        };
        let overhead = record.encode().unwrap().len();
        let key = record
            .pending_activation
            .as_mut()
            .unwrap()
            .license_key
            .as_mut()
            .unwrap();
        // JSON encodes each quote as two bytes.
        key.push_str(&"\"".repeat((MAX_BYTES - overhead) / 2));
        if (MAX_BYTES - overhead) % 2 == 1 {
            key.push('a');
        }
        let at_limit = record.encode().unwrap();
        assert_eq!(at_limit.len(), MAX_BYTES);
        assert!(decode_stored_record(&at_limit).is_ok());

        record
            .pending_activation
            .as_mut()
            .unwrap()
            .license_key
            .as_mut()
            .unwrap()
            .push('a');
        assert_eq!(
            record.encode().err(),
            Some(Failure::new(ErrorCode::InvalidData))
        );
        let oversized = serde_json::to_vec(&record).unwrap();
        assert_eq!(
            decode_stored_record(&oversized),
            Err(Failure::new(ErrorCode::InvalidData))
        );
    }
}
