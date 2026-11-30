//! Lenient streaming `serde::de` field visitors for models.dev payloads.

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::borrow::Cow;
use std::fmt;

pub(super) struct ModelsDevModel<'a> {
    pub(super) id: Cow<'a, str>,
    pub(super) tool_call: Option<bool>,
    pub(super) reasoning: Option<bool>,
    pub(super) structured_output: Option<bool>,
    pub(super) context: Option<i64>,
    pub(super) max_output: Option<i64>,
    pub(super) input_price: Option<f64>,
    pub(super) output_price: Option<f64>,
    pub(super) cached_price: Option<f64>,
    pub(super) modalities_input: Option<Vec<Cow<'a, str>>>,
    pub(super) modalities_output: Option<Vec<Cow<'a, str>>>,
    pub(super) family: Option<Cow<'a, str>>,
    pub(super) status: Option<Cow<'a, str>>,
    pub(super) provider_npm: Option<Cow<'a, str>>,
}

pub(super) enum FieldVal<T> {
    Null,
    Valid(T),
    Invalid,
}

macro_rules! impl_seed_any {
    ($seed:ty, $val:ty) => {
        impl<'de> DeserializeSeed<'de> for $seed {
            type Value = $val;
            fn deserialize<D: Deserializer<'de>>(
                self,
                d: D,
            ) -> std::result::Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }
        }
    };
}

macro_rules! reject_scalars {
    ($out:ty, $ret:expr; $($kind:ident),* $(,)?) => {
        $(reject_scalars!(@one $kind, $out, $ret);)*
    };
    (@one bool, $out:ty, $ret:expr) => {
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<$out, E> { Ok($ret) }
    };
    (@one i64, $out:ty, $ret:expr) => {
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<$out, E> { Ok($ret) }
    };
    (@one u64, $out:ty, $ret:expr) => {
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<$out, E> { Ok($ret) }
    };
    (@one f64, $out:ty, $ret:expr) => {
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<$out, E> { Ok($ret) }
    };
    (@one str, $out:ty, $ret:expr) => {
        fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<$out, E> { Ok($ret) }
    };
    (@one unit, $out:ty, $ret:expr) => {
        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<$out, E> { Ok($ret) }
    };
    (@one seq, $out:ty, $ret:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<$out, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($ret)
        }
    };
    (@one map, $out:ty, $ret:expr) => {
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<$out, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($ret)
        }
    };
}

/// Lenient string reader for provider-level `"npm"` (non-strings become `None`).
pub(super) struct LenientOptStr;
impl_seed_any!(LenientOptStr, Option<Cow<'de, str>>);
impl<'de> Visitor<'de> for LenientOptStr {
    type Value = Option<Cow<'de, str>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an optional string")
    }
    fn visit_borrowed_str<E: serde::de::Error>(
        self,
        v: &'de str,
    ) -> std::result::Result<Self::Value, E> {
        Ok(Some(Cow::Borrowed(v)))
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
        Ok(Some(Cow::Owned(v.to_owned())))
    }
    fn visit_string<E: serde::de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
        Ok(Some(Cow::Owned(v)))
    }
    reject_scalars!(Self::Value, None; bool, i64, u64, f64, unit, seq, map);
}

struct StrictStrField;
impl_seed_any!(StrictStrField, FieldVal<Cow<'de, str>>);
impl<'de> Visitor<'de> for StrictStrField {
    type Value = FieldVal<Cow<'de, str>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("string or null")
    }
    fn visit_borrowed_str<E: serde::de::Error>(
        self,
        v: &'de str,
    ) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(Cow::Borrowed(v)))
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(Cow::Owned(v.to_owned())))
    }
    fn visit_string<E: serde::de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(Cow::Owned(v)))
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, i64, u64, f64, seq, map);
}

struct StrictBoolField;
impl_seed_any!(StrictBoolField, FieldVal<bool>);
impl<'de> Visitor<'de> for StrictBoolField {
    type Value = FieldVal<bool>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bool or null")
    }
    fn visit_bool<E: serde::de::Error>(self, v: bool) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(v))
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; i64, u64, f64, str, seq, map);
}

struct StrictI64Field;
impl_seed_any!(StrictI64Field, FieldVal<i64>);
impl<'de> Visitor<'de> for StrictI64Field {
    type Value = FieldVal<i64>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("i64 or null")
    }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(v))
    }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
        Ok(i64::try_from(v).map_or(FieldVal::Invalid, FieldVal::Valid))
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, f64, str, seq, map);
}

struct StrictF64Field;
impl_seed_any!(StrictF64Field, FieldVal<f64>);
impl<'de> Visitor<'de> for StrictF64Field {
    type Value = FieldVal<f64>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("f64 or null")
    }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(v))
    }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(v as f64))
    }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Valid(v as f64))
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, str, seq, map);
}

struct StrictStrVecField;
impl_seed_any!(StrictStrVecField, FieldVal<Vec<Cow<'de, str>>>);
impl<'de> Visitor<'de> for StrictStrVecField {
    type Value = FieldVal<Vec<Cow<'de, str>>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("array of strings or null")
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        let mut invalid = false;
        while let Some(item) = seq.next_element_seed(StrictStrField)? {
            match item {
                FieldVal::Valid(s) if !invalid => out.push(s),
                _ => invalid = true,
            }
        }
        Ok(if invalid {
            FieldVal::Invalid
        } else {
            FieldVal::Valid(out)
        })
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, i64, u64, f64, str, map);
}

struct LimitFieldSeed;
impl_seed_any!(LimitFieldSeed, FieldVal<(Option<i64>, Option<i64>)>);
impl<'de> Visitor<'de> for LimitFieldSeed {
    type Value = FieldVal<(Option<i64>, Option<i64>)>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("limit object or null")
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let (mut ctx, mut out, mut invalid) = (None, None, false);
        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            match k.as_ref() {
                "context" => match map.next_value_seed(StrictI64Field)? {
                    FieldVal::Valid(v) => ctx = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                "output" => match map.next_value_seed(StrictI64Field)? {
                    FieldVal::Valid(v) => out = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(if invalid {
            FieldVal::Invalid
        } else {
            FieldVal::Valid((ctx, out))
        })
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, i64, u64, f64, str, seq);
}

struct CostFieldSeed;
impl_seed_any!(
    CostFieldSeed,
    FieldVal<(Option<f64>, Option<f64>, Option<f64>)>
);
impl<'de> Visitor<'de> for CostFieldSeed {
    type Value = FieldVal<(Option<f64>, Option<f64>, Option<f64>)>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cost object or null")
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let (mut inp, mut out, mut cache, mut invalid) = (None, None, None, false);
        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            match k.as_ref() {
                "input" => match map.next_value_seed(StrictF64Field)? {
                    FieldVal::Valid(v) => inp = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                "output" => match map.next_value_seed(StrictF64Field)? {
                    FieldVal::Valid(v) => out = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                "cache_read" => match map.next_value_seed(StrictF64Field)? {
                    FieldVal::Valid(v) => cache = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(if invalid {
            FieldVal::Invalid
        } else {
            FieldVal::Valid((inp, out, cache))
        })
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, i64, u64, f64, str, seq);
}

type ModalitiesPair<'a> = (Option<Vec<Cow<'a, str>>>, Option<Vec<Cow<'a, str>>>);

struct ModalitiesFieldSeed;
impl_seed_any!(ModalitiesFieldSeed, FieldVal<ModalitiesPair<'de>>);
impl<'de> Visitor<'de> for ModalitiesFieldSeed {
    type Value = FieldVal<ModalitiesPair<'de>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("modalities object or null")
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let (mut inp, mut out, mut invalid) = (None, None, false);
        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            match k.as_ref() {
                "input" => match map.next_value_seed(StrictStrVecField)? {
                    FieldVal::Valid(v) => inp = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                "output" => match map.next_value_seed(StrictStrVecField)? {
                    FieldVal::Valid(v) => out = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                },
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(if invalid {
            FieldVal::Invalid
        } else {
            FieldVal::Valid((inp, out))
        })
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, i64, u64, f64, str, seq);
}

struct ModelProviderFieldSeed;
impl_seed_any!(ModelProviderFieldSeed, FieldVal<Option<Cow<'de, str>>>);
impl<'de> Visitor<'de> for ModelProviderFieldSeed {
    type Value = FieldVal<Option<Cow<'de, str>>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("model provider object or null")
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(FieldVal::Null)
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let (mut npm, mut invalid) = (None, false);
        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            if k.as_ref() == "npm" {
                match map.next_value_seed(StrictStrField)? {
                    FieldVal::Valid(v) => npm = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => invalid = true,
                }
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(if invalid {
            FieldVal::Invalid
        } else {
            FieldVal::Valid(npm)
        })
    }
    reject_scalars!(Self::Value, FieldVal::Invalid; bool, i64, u64, f64, str, seq);
}

/// Lenient model entry deserializer: skips non-object entries and malformed models
/// without failing the enclosing streaming parse.
pub(super) struct LenientModelSeed;
impl_seed_any!(LenientModelSeed, Option<ModelsDevModel<'de>>);
impl<'de> Visitor<'de> for LenientModelSeed {
    type Value = Option<ModelsDevModel<'de>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a model object")
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut id: Option<Cow<'de, str>> = None;
        let (mut tool_call, mut reasoning, mut structured_output) = (None, None, None);
        let (mut context, mut max_output) = (None, None);
        let (mut input_price, mut output_price, mut cached_price) = (None, None, None);
        let (mut modalities_input, mut modalities_output) = (None, None);
        let (mut family, mut status, mut provider_npm) = (None, None, None);
        let mut malformed = false;

        while let Some(k) = map.next_key::<Cow<'de, str>>()? {
            if malformed {
                let _ = map.next_value::<IgnoredAny>()?;
                continue;
            }
            match k.as_ref() {
                "id" => match map.next_value_seed(StrictStrField)? {
                    FieldVal::Valid(v) => id = Some(v),
                    FieldVal::Null | FieldVal::Invalid => malformed = true,
                },
                "tool_call" => match map.next_value_seed(StrictBoolField)? {
                    FieldVal::Valid(v) => tool_call = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "reasoning" => match map.next_value_seed(StrictBoolField)? {
                    FieldVal::Valid(v) => reasoning = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "structured_output" => match map.next_value_seed(StrictBoolField)? {
                    FieldVal::Valid(v) => structured_output = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "limit" => match map.next_value_seed(LimitFieldSeed)? {
                    FieldVal::Valid((c, o)) => {
                        context = c;
                        max_output = o;
                    }
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "cost" => match map.next_value_seed(CostFieldSeed)? {
                    FieldVal::Valid((i, o, cr)) => {
                        input_price = i;
                        output_price = o;
                        cached_price = cr;
                    }
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "modalities" => match map.next_value_seed(ModalitiesFieldSeed)? {
                    FieldVal::Valid((mi, mo)) => {
                        modalities_input = mi;
                        modalities_output = mo;
                    }
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "family" => match map.next_value_seed(StrictStrField)? {
                    FieldVal::Valid(v) => family = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "status" => match map.next_value_seed(StrictStrField)? {
                    FieldVal::Valid(v) => status = Some(v),
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                "provider" => match map.next_value_seed(ModelProviderFieldSeed)? {
                    FieldVal::Valid(npm) => provider_npm = npm,
                    FieldVal::Null => {}
                    FieldVal::Invalid => malformed = true,
                },
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        if malformed {
            return Ok(None);
        }
        let Some(id) = id else {
            return Ok(None);
        };
        Ok(Some(ModelsDevModel {
            id,
            tool_call,
            reasoning,
            structured_output,
            context,
            max_output,
            input_price,
            output_price,
            cached_price,
            modalities_input,
            modalities_output,
            family,
            status,
            provider_npm,
        }))
    }
    reject_scalars!(Self::Value, None; bool, i64, u64, f64, str, unit, seq);
}
