//! Walks NBT without building it in memory, so that damaged or hostile data cannot use much of it.

const MAX_DEPTH: usize = 512;

pub type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Tag {
    End,
    Byte,
    Short,
    Int,
    Long,
    Float,
    Double,
    ByteArray,
    String,
    List,
    Compound,
    IntArray,
    LongArray,
}

impl Tag {
    fn parse(id: u8) -> Result<Self> {
        Ok(match id {
            0 => Self::End,
            1 => Self::Byte,
            2 => Self::Short,
            3 => Self::Int,
            4 => Self::Long,
            5 => Self::Float,
            6 => Self::Double,
            7 => Self::ByteArray,
            8 => Self::String,
            9 => Self::List,
            10 => Self::Compound,
            11 => Self::IntArray,
            12 => Self::LongArray,
            _ => return Err("it contains an unknown type of value"),
        })
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    depth: usize,
}

impl<'a> Reader<'a> {
    /// Opens the unnamed compound that every chunk is stored in.
    pub fn open(data: &'a [u8]) -> Result<Self> {
        let mut reader = Self { data, depth: 0 };
        if Tag::parse(reader.u8()?)? != Tag::Compound {
            return Err("it does not start with a compound");
        }
        reader.string()?;

        Ok(reader)
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self
            .data
            .split_at_checked(length)
            .ok_or("it ends too early")?;
        self.data = rest;

        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| "it ends too early")
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn length(&mut self) -> Result<usize> {
        usize::try_from(i32::from_be_bytes(self.array()?)).map_err(|_| "it has a negative length")
    }

    pub fn string(&mut self) -> Result<&'a [u8]> {
        let length = u16::from_be_bytes(self.array()?);
        self.take(length.into())
    }

    /// Calls `visit` for each field of a compound. It has to consume the value.
    pub fn compound(
        &mut self,
        mut visit: impl FnMut(&mut Self, &'a [u8], Tag) -> Result<()>,
    ) -> Result<()> {
        self.nested(|reader| {
            loop {
                let tag = Tag::parse(reader.u8()?)?;
                if tag == Tag::End {
                    return Ok(());
                }
                let name = reader.string()?;
                visit(reader, name, tag)?;
            }
        })
    }

    /// Calls `visit` for each element of a list, and returns how many there are.
    pub fn list(&mut self, mut visit: impl FnMut(&mut Self, Tag) -> Result<()>) -> Result<usize> {
        self.nested(|reader| {
            let tag = Tag::parse(reader.u8()?)?;
            // Minecraft treats a negative length as an empty list.
            let length = usize::try_from(i32::from_be_bytes(reader.array()?)).unwrap_or(0);
            if tag == Tag::End && length > 0 {
                return Err("it has a list without a type");
            }
            for _ in 0..length {
                visit(reader, tag)?;
            }

            Ok(length)
        })
    }

    fn nested<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err("it is nested too deeply");
        }
        self.depth += 1;
        let result = read(self);
        self.depth -= 1;

        result
    }

    /// Reads a whole number of any size, and skips every other type.
    pub fn number(&mut self, tag: Tag) -> Result<Option<i64>> {
        Ok(Some(match tag {
            Tag::Byte => i8::from_be_bytes(self.array()?).into(),
            Tag::Short => i16::from_be_bytes(self.array()?).into(),
            Tag::Int => i32::from_be_bytes(self.array()?).into(),
            Tag::Long => i64::from_be_bytes(self.array()?),
            _ => return self.skip(tag).map(|()| None),
        }))
    }

    /// Reads text, and skips every other type.
    pub fn text(&mut self, tag: Tag) -> Result<Option<String>> {
        match tag {
            Tag::String => Ok(Some(String::from_utf8_lossy(self.string()?).into_owned())),
            _ => self.skip(tag).map(|()| None),
        }
    }

    /// Reads an array of exactly two numbers, and skips everything else.
    pub fn pair(&mut self, tag: Tag) -> Result<Option<(i64, i64)>> {
        if tag != Tag::IntArray {
            return self.skip(tag).map(|()| None);
        }
        let length = self.length()?;
        let bytes = self.take(length.checked_mul(4).ok_or("it ends too early")?)?;
        let &[a, b, c, d, e, f, g, h] = bytes else {
            return Ok(None);
        };

        Ok(Some((
            i32::from_be_bytes([a, b, c, d]).into(),
            i32::from_be_bytes([e, f, g, h]).into(),
        )))
    }

    pub fn skip(&mut self, tag: Tag) -> Result<()> {
        let size = match tag {
            Tag::End => 0,
            Tag::Byte => 1,
            Tag::Short => 2,
            Tag::Int | Tag::Float => 4,
            Tag::Long | Tag::Double => 8,
            Tag::String => {
                self.string()?;
                0
            }
            Tag::ByteArray => self.length()?,
            Tag::IntArray => self.length()?.checked_mul(4).ok_or("it ends too early")?,
            Tag::LongArray => self.length()?.checked_mul(8).ok_or("it ends too early")?,
            Tag::Compound => return self.compound(|reader, _, tag| reader.skip(tag)),
            Tag::List => return self.list(|reader, tag| reader.skip(tag)).map(drop),
        };

        self.take(size).map(drop)
    }
}

#[cfg(test)]
pub mod fixtures {
    /// Writes a named field, or the start of a nested one.
    pub fn field(tag: u8, name: &str, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![tag];
        bytes.extend((name.len() as u16).to_be_bytes());
        bytes.extend(name.as_bytes());
        bytes.extend(payload);
        bytes
    }

    pub fn text(value: &str) -> Vec<u8> {
        let mut bytes = (value.len() as u16).to_be_bytes().to_vec();
        bytes.extend(value.as_bytes());
        bytes
    }

    pub fn compound(fields: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = fields.concat();
        bytes.push(0);
        bytes
    }

    pub fn list(tag: u8, elements: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![tag];
        bytes.extend((elements.len() as i32).to_be_bytes());
        bytes.extend(elements.concat());
        bytes
    }

    pub fn root(fields: &[Vec<u8>]) -> Vec<u8> {
        field(10, "", &compound(fields))
    }
}

#[cfg(test)]
mod tests {
    use super::{fixtures::*, *};

    fn check(data: &[u8]) -> Result<()> {
        Reader::open(data)?.skip(Tag::Compound)
    }

    #[test]
    fn skips_every_type() {
        let data = root(&[
            field(1, "a", &[1]),
            field(2, "b", &[1; 2]),
            field(3, "c", &[1; 4]),
            field(4, "d", &[1; 8]),
            field(5, "e", &[1; 4]),
            field(6, "f", &[1; 8]),
            field(7, "g", &[0, 0, 0, 2, 9, 9]),
            field(8, "h", &text("hello")),
            field(9, "i", &list(10, &[compound(&[]), compound(&[])])),
            field(9, "empty", &list(0, &[])),
            field(10, "j", &compound(&[field(1, "k", &[1])])),
            field(11, "l", &[0, 0, 0, 1, 1, 1, 1, 1]),
            field(12, "m", &[0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
        ]);
        assert_eq!(check(&data), Ok(()));

        for cut in 0..data.len() {
            assert!(check(&data[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn rejects_nonsense() {
        assert!(check(&[]).is_err());
        assert!(check(&[1, 0, 0]).is_err());
        assert!(check(&root(&[field(13, "a", &[])])).is_err());
        assert!(check(&root(&[field(7, "a", &(-1i32).to_be_bytes())])).is_err());
        assert!(check(&root(&[field(12, "a", &i32::MAX.to_be_bytes())])).is_err());
        assert!(check(&root(&[field(9, "a", &[0, 0, 0, 0, 1])])).is_err());
    }

    #[test]
    fn limits_the_depth() {
        let nested = |depth: usize| {
            let mut data = vec![10, 0, 0];
            data.extend([10, 0, 0].repeat(depth));
            data.extend(vec![0; depth + 1]);
            data
        };
        assert_eq!(check(&nested(500)), Ok(()));
        assert!(check(&nested(600)).is_err());
        assert!(check(&nested(1_000_000)).is_err());
    }
}
