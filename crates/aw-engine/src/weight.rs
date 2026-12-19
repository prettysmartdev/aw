//! How much host memory a value a hook sent takes, roughly.
//!
//! What a hook passes to the host is lifted out of its store into host
//! memory, where the hook's memory cap does not count it. The host bounds
//! what it keeps of such values by their weight: the bytes of their strings
//! and lists, plus what each string, list and variant costs on its own, so
//! that a million empty strings weigh what they take.

use serde::ser::{self, Serialize};

/// What a string or list costs besides its contents: its pointer, length
/// and capacity.
const HEADER: usize = 3 * std::mem::size_of::<usize>();

/// What a variant or an option costs besides its payload.
const TAG: usize = std::mem::size_of::<usize>();

/// The weight of `value` in bytes, saturating.
pub(crate) fn weight<T: Serialize + ?Sized>(value: &T) -> usize {
    let mut scale = Scale(0);
    // The scale never fails; a value that refuses to serialise weighs what
    // was counted until then.
    let _ = value.serialize(&mut scale);
    scale.0
}

/// `bytes` as whole mebibytes, rounded up, for a message.
pub(crate) fn mebibytes(bytes: usize) -> usize {
    bytes.div_ceil(1 << 20)
}

struct Scale(usize);

impl Scale {
    fn add(&mut self, bytes: usize) -> Result<(), Never> {
        self.0 = self.0.saturating_add(bytes);
        Ok(())
    }
}

/// The scale's error: it has none of its own.
#[derive(Debug)]
struct Never;

impl std::fmt::Display for Never {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the value could not be weighed")
    }
}

impl std::error::Error for Never {}

impl ser::Error for Never {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Never
    }
}

macro_rules! scalars {
    ($($method:ident: $ty:ty,)*) => {
        $(fn $method(self, _: $ty) -> Result<(), Never> {
            self.add(std::mem::size_of::<$ty>())
        })*
    };
}

impl ser::Serializer for &mut Scale {
    type Ok = ();
    type Error = Never;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    scalars! {
        serialize_bool: bool,
        serialize_i8: i8,
        serialize_i16: i16,
        serialize_i32: i32,
        serialize_i64: i64,
        serialize_u8: u8,
        serialize_u16: u16,
        serialize_u32: u32,
        serialize_u64: u64,
        serialize_f32: f32,
        serialize_f64: f64,
        serialize_char: char,
    }

    fn serialize_str(self, value: &str) -> Result<(), Never> {
        self.add(HEADER.saturating_add(value.len()))
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<(), Never> {
        self.add(HEADER.saturating_add(value.len()))
    }

    fn serialize_none(self) -> Result<(), Never> {
        self.add(TAG)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Never> {
        self.add(TAG)?;
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), Never> {
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Never> {
        Ok(())
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Result<(), Never> {
        self.add(TAG)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, value: &T) -> Result<(), Never> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        value: &T,
    ) -> Result<(), Never> {
        self.add(TAG)?;
        value.serialize(self)
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self, Never> {
        self.add(HEADER)?;
        Ok(self)
    }

    fn serialize_tuple(self, _: usize) -> Result<Self, Never> {
        Ok(self)
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self, Never> {
        Ok(self)
    }

    fn serialize_tuple_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self, Never> {
        self.add(TAG)?;
        Ok(self)
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self, Never> {
        self.add(HEADER)?;
        Ok(self)
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self, Never> {
        Ok(self)
    }

    fn serialize_struct_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self, Never> {
        self.add(TAG)?;
        Ok(self)
    }
}

macro_rules! elements {
    ($($trait:ident: $method:ident,)*) => {
        $(impl ser::$trait for &mut Scale {
            type Ok = ();
            type Error = Never;

            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Never> {
                value.serialize(&mut **self)
            }

            fn end(self) -> Result<(), Never> {
                Ok(())
            }
        })*
    };
}

elements! {
    SerializeSeq: serialize_element,
    SerializeTuple: serialize_element,
    SerializeTupleStruct: serialize_field,
    SerializeTupleVariant: serialize_field,
}

macro_rules! fields {
    ($($trait:ident,)*) => {
        $(impl ser::$trait for &mut Scale {
            type Ok = ();
            type Error = Never;

            fn serialize_field<T: Serialize + ?Sized>(&mut self, _: &'static str, value: &T) -> Result<(), Never> {
                value.serialize(&mut **self)
            }

            fn end(self) -> Result<(), Never> {
                Ok(())
            }
        })*
    };
}

fields! {
    SerializeStruct,
    SerializeStructVariant,
}

impl ser::SerializeMap for &mut Scale {
    type Ok = ();
    type Error = Never;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Never> {
        key.serialize(&mut **self)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Never> {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<(), Never> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::types::{HookError, ModelEvent};

    #[test]
    fn a_value_weighs_its_text_and_what_holds_it() {
        assert_eq!(weight(&()), 0);
        assert_eq!(weight("abc"), HEADER + 3);
        assert_eq!(weight(&vec![0u8; 1000]), HEADER + 1000);
        assert_eq!(weight(&Some(7u32)), TAG + 4);
        let event = ModelEvent::TextDelta("x".repeat(100));
        assert_eq!(weight(&event), TAG + HEADER + 100);
        let error = ModelEvent::Error(HookError::Unsupported);
        assert_eq!(weight(&error), 2 * TAG);
    }

    #[test]
    fn empty_strings_are_not_free() {
        let many = vec![String::new(); 1000];
        assert_eq!(weight(&many), HEADER + 1000 * HEADER);
        assert_eq!(weight(&(many.clone(), many)), 2 * (HEADER + 1000 * HEADER));
    }

    #[test]
    fn mebibytes_round_up() {
        assert_eq!(mebibytes(0), 0);
        assert_eq!(mebibytes(1), 1);
        assert_eq!(mebibytes(1 << 20), 1);
        assert_eq!(mebibytes((1 << 20) + 1), 2);
    }
}
