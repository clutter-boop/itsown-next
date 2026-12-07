use std::borrow::Cow;

/// The exact host container, kept without the slack of the translator's
/// vector. A deflate stream is kept only when it costs fewer payload bytes
/// than the original, so every shader can still be served from RAM without
/// consulting the translation cache, including with compression turned off.
pub(super) enum Dxil {
    Raw(Box<[u8]>),
    Packed { bytes: Box<[u8]>, logical: usize },
}

impl Dxil {
    pub(super) fn new(raw: Vec<u8>, compress: bool) -> Self {
        if compress && !raw.is_empty() {
            let mut bytes = vec![0; raw.len() - 1];
            let (packed, rc) = zlib_rs::compress_slice(&mut bytes, &raw, zlib_rs::DeflateConfig::new(1));
            if rc == zlib_rs::ReturnCode::Ok {
                let len = packed.len();
                bytes.truncate(len);
                return Self::Packed { bytes: bytes.into_boxed_slice(), logical: raw.len() };
            }
        }
        Self::Raw(raw.into_boxed_slice())
    }

    pub(super) fn stored(&self) -> usize {
        match self {
            Self::Raw(bytes) | Self::Packed { bytes, .. } => bytes.len(),
        }
    }

    pub(super) fn logical(&self) -> usize {
        match self {
            Self::Raw(bytes) => bytes.len(),
            Self::Packed { logical, .. } => *logical,
        }
    }

    /// One host build's view of its code: the raw allocation borrowed, or
    /// a private copy inflated for that build. The build keeps it until
    /// the driver has returned, including any retry without a cached PSO.
    /// Nothing that just reads a translation's bindings calls this.
    pub(super) fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Self::Raw(bytes) => Some(Cow::Borrowed(bytes)),
            Self::Packed { bytes, logical } => {
                let mut raw = vec![0; *logical];
                let (decoded, rc) = zlib_rs::decompress_slice(&mut raw, bytes, zlib_rs::InflateConfig::default());
                (rc == zlib_rs::ReturnCode::Ok && decoded.len() == *logical).then_some(Cow::Owned(raw))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_bytes_are_exact_and_raw_bytes_are_borrowed() {
        let raw: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let packed = Dxil::new(raw.clone(), true);
        assert_eq!(packed.logical(), raw.len());
        assert!(packed.stored() < raw.len());
        let decoded = packed.bytes().unwrap();
        assert!(matches!(decoded, Cow::Owned(_)));
        assert_eq!(&*decoded, raw);

        for (bytes, compress) in [(raw.as_slice(), false), (&[42][..], true), (&[][..], true)] {
            let kept = Dxil::new(bytes.to_vec(), compress);
            assert_eq!(kept.logical(), bytes.len());
            assert_eq!(kept.stored(), bytes.len());
            assert!(matches!(kept.bytes(), Some(Cow::Borrowed(decoded)) if decoded == bytes));
        }
    }
}
