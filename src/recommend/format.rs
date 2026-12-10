//! Portable, bounded TF-IDF file encoding. All numeric fields are little endian.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use super::tfidf::{Features, MAX_TERMS, Term};

pub(super) const VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"ARXTFIDF";
const HEADER_BYTES: u64 = 32;
const CHECKSUM_BYTES: usize = 32;
const BUFFER_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    pub bytes: u64,
    modified: SystemTime,
}

impl FileStamp {
    pub fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(invalid("feature artifact must be a regular file"));
        }
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}

pub(super) fn write(file: &mut File, generation: i64, features: &Features) -> io::Result<String> {
    let rows = u32::try_from(features.paper_ids.len()).map_err(|_| invalid("too many papers"))?;
    let terms =
        u32::try_from(features.terms.len()).map_err(|_| invalid("too many TF-IDF terms"))?;
    let entries =
        u32::try_from(features.values.len()).map_err(|_| invalid("too many TF-IDF entries"))?;
    if fixed_bytes(rows, terms, entries)
        + features
            .terms
            .iter()
            .map(|term| term.text.len() as u64)
            .sum::<u64>()
        + CHECKSUM_BYTES as u64
        > MAX_FILE_BYTES
    {
        return Err(invalid("feature file exceeds the supported size"));
    }
    let mut out = BufWriter::with_capacity(
        BUFFER_BYTES,
        Hashing {
            inner: file,
            hash: Sha256::new(),
        },
    );
    out.write_all(MAGIC)?;
    out.write_all(&VERSION.to_le_bytes())?;
    out.write_all(&generation.to_le_bytes())?;
    for count in [rows, terms, entries] {
        out.write_all(&count.to_le_bytes())?;
    }
    for id in &features.paper_ids {
        out.write_all(&id.to_le_bytes())?;
    }
    for term in &features.terms {
        out.write_all(&(term.text.len() as u32).to_le_bytes())?;
        out.write_all(term.text.as_bytes())?;
        out.write_all(&term.idf.to_le_bytes())?;
    }
    for offset in &features.offsets {
        out.write_all(&offset.to_le_bytes())?;
    }
    for column in &features.columns {
        out.write_all(&column.to_le_bytes())?;
    }
    for value in &features.values {
        out.write_all(&value.to_le_bytes())?;
    }
    let Hashing { inner: file, hash } = out.into_inner().map_err(|error| error.into_error())?;
    let checksum = hash.finalize();
    file.write_all(&checksum)?;
    file.sync_all()?;
    Ok(format!("{checksum:x}"))
}

pub(super) fn load(
    path: &Path,
    generation: i64,
    checksum: &str,
) -> io::Result<(Features, FileStamp)> {
    read_checked(path, checksum, |input, bytes| {
        decode(input, generation, bytes)
    })
}

pub(super) fn recheck(path: &Path, checksum: &str) -> io::Result<FileStamp> {
    read_checked(path, checksum, |input, _| {
        io::copy(input, &mut io::sink())?;
        Ok(())
    })
    .map(|(_, stamp)| stamp)
}

fn read_checked<T>(
    path: &Path,
    checksum: &str,
    read_payload: impl FnOnce(&mut dyn BufRead, u64) -> io::Result<T>,
) -> io::Result<(T, FileStamp)> {
    let stamp = FileStamp::read(path)?;
    if !(HEADER_BYTES + CHECKSUM_BYTES as u64..=MAX_FILE_BYTES).contains(&stamp.bytes) {
        return Err(invalid("feature file size is out of range"));
    }
    let bytes = stamp.bytes - CHECKSUM_BYTES as u64;
    let mut file = File::open(path)?;
    let mut input = BufReader::with_capacity(
        BUFFER_BYTES,
        Hashing {
            inner: (&mut file).take(bytes),
            hash: Sha256::new(),
        },
    );
    let data = read_payload(&mut input, bytes)?;
    if !input.fill_buf()?.is_empty() || input.get_ref().inner.limit() != 0 {
        return Err(invalid("feature payload size does not match"));
    }
    let digest = input.into_inner().hash.finalize();
    let trailer = read_bytes::<CHECKSUM_BYTES>(&mut file)?;
    if digest[..] != trailer || format!("{digest:x}") != checksum {
        return Err(invalid("feature file checksum does not match"));
    }
    if file.read(&mut [0])? != 0 || FileStamp::read(path)? != stamp {
        return Err(invalid("feature file changed while it was read"));
    }
    Ok((data, stamp))
}

fn decode(input: &mut dyn BufRead, generation: i64, bytes: u64) -> io::Result<Features> {
    if &read_bytes::<8>(input)? != MAGIC
        || read_u32(input)? != VERSION
        || i64::from_le_bytes(read_bytes(input)?) != generation
    {
        return Err(invalid("feature file format or generation does not match"));
    }
    let rows = read_u32(input)?;
    let terms = read_u32(input)?;
    let entries = read_u32(input)?;
    if terms as usize > MAX_TERMS
        || u64::from(entries) > u64::from(rows) * u64::from(terms)
        || (rows == 0 && terms != 0)
    {
        return Err(invalid("feature matrix dimensions are out of range"));
    }
    let mut text_bytes = bytes
        .checked_sub(fixed_bytes(rows, terms, entries))
        .ok_or_else(|| invalid("feature matrix dimensions exceed the file size"))?;
    let paper_ids = read_vec(rows as usize, || Ok(i64::from_le_bytes(read_bytes(input)?)))?;
    if !paper_ids.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(invalid("feature paper IDs are unordered or repeated"));
    }
    let max_idf = (1.0 + f64::from(rows)).ln() + 1.0;
    let terms = read_vec(terms as usize, || {
        let length = read_u32(input)?;
        text_bytes = text_bytes
            .checked_sub(u64::from(length))
            .ok_or_else(|| invalid("feature vocabulary exceeds the file size"))?;
        let mut text = reserve(length as usize)?;
        text.resize(length as usize, 0);
        input.read_exact(&mut text)?;
        let text = String::from_utf8(text).map_err(|_| invalid("feature term is not UTF-8"))?;
        let idf = f64::from_le_bytes(read_bytes(input)?);
        if !valid_term(&text) || !(1.0..=max_idf).contains(&idf) {
            return Err(invalid("invalid feature vocabulary entry"));
        }
        Ok(Term { text, idf })
    })?;
    if text_bytes != 0 || !terms.windows(2).all(|pair| pair[0].text < pair[1].text) {
        return Err(invalid("feature vocabulary is the wrong size or order"));
    }
    let offsets = read_vec(rows as usize + 1, || read_u32(input))?;
    if offsets[0] != 0
        || offsets.last() != Some(&entries)
        || !offsets.windows(2).all(|pair| pair[0] <= pair[1])
    {
        return Err(invalid("feature matrix offsets are invalid"));
    }
    let columns = read_vec(entries as usize, || read_u32(input))?;
    let values = read_vec(entries as usize, || {
        Ok(f32::from_le_bytes(read_bytes(input)?))
    })?;
    let features = Features {
        paper_ids,
        terms,
        offsets,
        columns,
        values,
    };
    for row in 0..rows as usize {
        let (columns, values) = features.row(row);
        if !columns.windows(2).all(|pair| pair[0] < pair[1])
            || columns
                .last()
                .is_some_and(|&last| last as usize >= features.terms.len())
            || values.iter().any(|&value| !(value > 0.0 && value <= 1.0))
        {
            return Err(invalid("invalid sparse feature row"));
        }
        if !values.is_empty() {
            let norm = values
                .iter()
                .map(|&value| f64::from(value).powi(2))
                .sum::<f64>()
                .sqrt();
            if (norm - 1.0).abs() > 1e-5 {
                return Err(invalid("feature row must have unit norm"));
            }
        }
    }
    Ok(features)
}

fn fixed_bytes(rows: u32, terms: u32, entries: u32) -> u64 {
    HEADER_BYTES + u64::from(rows) * 12 + 4 + u64::from(terms) * 12 + u64::from(entries) * 8
}

fn valid_term(text: &str) -> bool {
    let mut words = text.split(' ');
    let valid_word = |word: &str| {
        word.len() >= 2
            && (word.as_bytes()[0].is_ascii_alphabetic() || word.starts_with('_'))
            && word
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    };
    words.next().is_some_and(valid_word)
        && words.next().is_none_or(valid_word)
        && words.next().is_none()
}

fn read_bytes<const N: usize>(input: &mut dyn Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_u32(input: &mut dyn Read) -> io::Result<u32> {
    Ok(u32::from_le_bytes(read_bytes(input)?))
}

fn reserve<T>(count: usize) -> io::Result<Vec<T>> {
    let mut vector = Vec::new();
    vector
        .try_reserve_exact(count)
        .map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;
    Ok(vector)
}

fn read_vec<T>(count: usize, mut read: impl FnMut() -> io::Result<T>) -> io::Result<Vec<T>> {
    let mut vector = reserve(count)?;
    for _ in 0..count {
        vector.push(read()?);
    }
    Ok(vector)
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

struct Hashing<T> {
    inner: T,
    hash: Sha256,
}

impl<T: Read> Read for Hashing<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let bytes = self.inner.read(buffer)?;
        self.hash.update(&buffer[..bytes]);
        Ok(bytes)
    }
}

impl<T: Write> Write for Hashing<T> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let bytes = self.inner.write(buffer)?;
        self.hash.update(&buffer[..bytes]);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Features {
        Features {
            paper_ids: vec![2, 4],
            terms: vec![Term {
                text: "kernel density".to_owned(),
                idf: 1.3,
            }],
            offsets: vec![0, 1, 1],
            columns: vec![0],
            values: vec![1.0],
        }
    }

    #[test]
    fn reads_the_portable_format_and_validates_payload_and_trailer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("matrix.bin");
        let features = sample();
        let checksum = write(&mut File::create(&path).unwrap(), 7, &features).unwrap();
        assert_eq!(load(&path, 7, &checksum).unwrap().0, features);
        assert_eq!(
            recheck(&path, &checksum).unwrap(),
            FileStamp::read(&path).unwrap()
        );
        assert!(load(&path, 8, &checksum).is_err());
        assert!(load(&path, 7, &"0".repeat(64)).is_err());
        let mut with_trailing_data = fs::read(&path).unwrap();
        with_trailing_data.push(0);
        fs::write(&path, with_trailing_data).unwrap();
        assert!(load(&path, 7, &checksum).is_err());
    }

    #[test]
    fn rejects_invalid_dimensions_and_sparse_values_even_with_a_valid_checksum() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("matrix.bin");
        for damaged in [
            Features {
                paper_ids: vec![2, 2],
                ..sample()
            },
            Features {
                offsets: vec![0, 2, 1],
                ..sample()
            },
            Features {
                columns: vec![1],
                ..sample()
            },
            Features {
                values: vec![f32::NAN],
                ..sample()
            },
            Features {
                values: vec![0.25],
                ..sample()
            },
        ] {
            let checksum = write(&mut File::create(&path).unwrap(), 7, &damaged).unwrap();
            assert!(load(&path, 7, &checksum).is_err());
        }
        let _checksum = write(&mut File::create(&path).unwrap(), 7, &sample()).unwrap();
        let mut file = fs::read(&path).unwrap();
        file[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        let payload = file.len() - CHECKSUM_BYTES;
        let digest = Sha256::digest(&file[..payload]);
        file[payload..].copy_from_slice(&digest);
        fs::write(&path, file).unwrap();
        let error = load(&path, 7, &format!("{digest:x}")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("exceed the file size"));
    }
}
