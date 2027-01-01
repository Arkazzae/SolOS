//! Versioned Xbox snapshots. Guest pages, device and thread state, partially
//! issued graphics operations, open handles and writable partitions travel
//! together. The game image and the host's DVD reader stay on the host.

/// RAM and the sparse raw disk and filesystem all store fixed 4 KiB
/// pages. Transfer only allocated pages and copy each in one piece.
pub(crate) mod pages {
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
    use std::collections::BTreeMap;

    type Page = Box<[u8; 4096]>;

    struct Bytes<'a>(&'a [u8]);

    impl Serialize for Bytes<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(self.0)
        }
    }

    pub fn write<'a, K: Serialize, S: Serializer>(
        count: usize,
        pages: impl Iterator<Item = (K, &'a Page)>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(count))?;
        for (index, page) in pages {
            map.serialize_entry(&index, &Bytes(&page[..]))?;
        }
        map.end()
    }

    pub fn serialize<S: Serializer>(
        pages: &BTreeMap<u64, Page>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        write(pages.len(), pages.iter(), s)
    }

    pub fn deserialize<'de, K, D>(d: D) -> Result<BTreeMap<K, Page>, D::Error>
    where
        K: Ord + Deserialize<'de>,
        D: Deserializer<'de>,
    {
        let entries = BTreeMap::<K, &[u8]>::deserialize(d)?;
        entries.into_iter().map(|(index, bytes)| {
            let page: &[u8; 4096] = bytes.try_into().map_err(|_| de::Error::custom("invalid Xbox page size"))?;
            Ok((index, Box::new(*page)))
        }).collect()
    }
}
