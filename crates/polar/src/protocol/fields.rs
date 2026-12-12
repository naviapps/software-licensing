use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use std::{borrow::Cow, fmt};

use super::bad_response;
use software_licensing::Failure;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(field_identifier, rename_all = "snake_case")]
pub(super) enum Member {
    Id,
    OrganizationId,
    BenefitId,
    Key,
    Status,
    ExpiresAt,
    Activation,
    LicenseKey,
    LicenseKeyId,
    CreatedAt,
    Error,
    #[serde(other)]
    Unknown,
}

#[derive(Default)]
pub(super) enum Text<'a> {
    #[default]
    Missing,
    Null,
    Value(Cow<'a, str>),
}

impl<'a> Text<'a> {
    pub(super) fn value(self) -> Option<Cow<'a, str>> {
        match self {
            Self::Value(value) => Some(value),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Fields<'a> {
    values: [Text<'a>; Member::Unknown as usize],
    valid: bool,
}

impl<'a> Fields<'a> {
    pub(super) fn take(&mut self, member: Member) -> Text<'a> {
        std::mem::take(&mut self.values[member as usize])
    }

    pub(super) fn require_object(&self) -> Result<(), Failure> {
        self.valid.then_some(()).ok_or_else(bad_response)
    }
}

pub(super) fn reply(body: &str, nested: Member) -> Result<(Fields<'_>, Fields<'_>), Failure> {
    let mut envelope = Fields::default();
    let mut embedded = Fields::default();
    read(
        body,
        Projection::Reply(&mut envelope, Some((nested, &mut embedded))),
    )?;
    envelope.require_object()?;
    Ok((envelope, embedded))
}

pub(super) fn is_rejection(body: &str, code: &str) -> bool {
    let mut fields = Fields::default();
    read(body, Projection::Rejection(&mut fields)).is_ok()
        && fields.valid
        && fields.take(Member::Error).value().as_deref() == Some(code)
}

fn read<'a>(body: &'a str, projection: Projection<'_, 'a>) -> Result<(), Failure> {
    let mut reader = serde_json::Deserializer::from_str(body);
    projection
        .deserialize(&mut reader)
        .and_then(|()| reader.end())
        .map_err(|_| bad_response())
}

// Visit all values through the strict decoder. An unknown field is discarded
// without storage, and malformed strings or numbers still reject the body.
enum Projection<'slot, 'json> {
    Skip,
    Text(&'slot mut Text<'json>),
    Reply(
        &'slot mut Fields<'json>,
        Option<(Member, &'slot mut Fields<'json>)>,
    ),
    Rejection(&'slot mut Fields<'json>),
}

impl<'de> DeserializeSeed<'de> for Projection<'_, 'de> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<(), D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Projection<'_, 'de> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<(), E> {
        if let Self::Text(slot) = self {
            *slot = Text::Value(Cow::Borrowed(value));
        }
        Ok(())
    }
    fn visit_str<E>(self, value: &str) -> Result<(), E> {
        if let Self::Text(slot) = self {
            *slot = Text::Value(Cow::Owned(value.to_owned()));
        }
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        if let Self::Text(slot) = self {
            *slot = Text::Null;
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        while sequence.next_element_seed(Self::Skip)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let (fields, mut nested, rejection) = match self {
            Self::Reply(fields, nested) => (fields, nested, false),
            Self::Rejection(fields) => (fields, None, true),
            _ => {
                while map.next_entry_seed(Self::Skip, Self::Skip)?.is_some() {}
                return Ok(());
            }
        };
        fields.valid = true;
        let mut seen = 0u16;
        while let Some(member) = map.next_key::<Member>()? {
            let projection = if member == Member::Unknown || (member == Member::Error) != rejection
            {
                Self::Skip
            } else {
                let bit = 1 << member as usize;
                // Keep a nested shape error until the protocol examines that object.
                fields.valid &= seen & bit == 0;
                seen |= bit;
                match &mut nested {
                    Some((key, slot)) if *key == member => Projection::Reply(slot, None),
                    _ if matches!(member, Member::Activation | Member::LicenseKey) => Self::Skip,
                    _ => Projection::Text(&mut fields.values[member as usize]),
                }
            };
            map.next_value_seed(projection)?;
        }
        Ok(())
    }
}
