//! Bounded PNG storage under the instance thumbnail cache directory.

use std::fs::{self, File, Metadata};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub(super) const MAX_EDGE: u32 = 320;
pub(super) const MAX_BYTES: usize = 1024 * 1024;

pub(super) struct Cache {
    root: PathBuf,
}

impl Cache {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("thumbs"),
        }
    }

    fn paper_directory(&self, arxiv_id: &str) -> PathBuf {
        self.root
            .join(format!("{:x}", Sha256::digest(arxiv_id.as_bytes())))
    }

    pub fn read(&self, arxiv_id: &str, version: i64) -> Option<Vec<u8>> {
        let directory = self.paper_directory(arxiv_id);
        check_directory(&self.root).ok()?;
        check_directory(&directory).ok()?;
        let path = directory.join(format!("{version}.png"));
        let meta = path.symlink_metadata().ok()?;
        if !ordinary(&meta) || !meta.is_file() || meta.len() > MAX_BYTES as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        valid_png(&bytes).then_some(bytes)
    }

    pub fn stage(&self, arxiv_id: &str, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
        if !valid_png(bytes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid thumbnail PNG",
            ));
        }
        create_directory(&self.root)?;
        let directory = self.paper_directory(arxiv_id);
        create_directory(&directory)?;
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        Ok(staged)
    }

    pub fn publish(
        &self,
        arxiv_id: &str,
        version: i64,
        staged: tempfile::NamedTempFile,
    ) -> io::Result<()> {
        let directory = self.paper_directory(arxiv_id);
        check_directory(&self.root)?;
        check_directory(&directory)?;
        let destination = directory.join(format!("{version}.png"));
        match destination.symlink_metadata() {
            Ok(metadata) if ordinary(&metadata) && metadata.is_file() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid existing thumbnail",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        #[cfg(windows)]
        {
            replace_windows(staged, &destination)
        }
        #[cfg(not(windows))]
        {
            staged
                .persist(destination)
                .map(|_| ())
                .map_err(|error| error.error)
        }
    }

    pub fn clean(&self, arxiv_id: &str) -> io::Result<usize> {
        let directory = self.paper_directory(arxiv_id);
        return_missing_as_empty(
            check_directory(&self.root)
                .and_then(|()| check_directory(&directory))
                .and_then(|()| {
                    let mut removed = 0;
                    for entry in fs::read_dir(directory)? {
                        let entry = entry?;
                        if version_file(&entry.file_name()) && !entry.file_type()?.is_dir() {
                            fs::remove_file(entry.path())?;
                            removed += 1;
                        }
                    }
                    Ok(removed)
                }),
        )
    }
}

#[cfg(windows)]
fn replace_windows(staged: tempfile::NamedTempFile, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        SetFileAttributesW,
    };

    let temporary = staged.into_temp_path();
    let source: Vec<u16> = temporary.as_os_str().encode_wide().chain([0]).collect();
    let target: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
    // ReplaceFile-style move keeps readers on either complete PNG across replacement.
    if unsafe { SetFileAttributesW(source.as_ptr(), FILE_ATTRIBUTE_NORMAL) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn return_missing_as_empty(result: io::Result<usize>) -> io::Result<usize> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        result => result,
    }
}

fn version_file(name: &std::ffi::OsStr) -> bool {
    let Some(version) = name.to_str().and_then(|name| name.strip_suffix(".png")) else {
        return false;
    };
    version
        .parse::<i64>()
        .is_ok_and(|number| number > 0 && number.to_string() == version)
}

fn create_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => check_directory(path),
        Err(error) => Err(error),
    }
}

fn check_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_dir() && ordinary(&meta) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid thumbnail cache directory",
        ))
    }
}

fn ordinary(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn valid_png(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_BYTES {
        return false;
    }
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: 2 * MAX_BYTES,
        },
    );
    let Ok(info) = decoder.read_header_info() else {
        return false;
    };
    if !(1..=MAX_EDGE).contains(&info.width) || !(1..=MAX_EDGE).contains(&info.height) {
        return false;
    }
    let Ok(mut reader) = decoder.read_info() else {
        return false;
    };
    let Some(size) = reader.output_buffer_size() else {
        return false;
    };
    if size > MAX_EDGE as usize * MAX_EDGE as usize * 8 || reader.info().animation_control.is_some()
    {
        return false;
    }
    reader.next_frame(&mut vec![0; size]).is_ok() && reader.finish().is_ok()
}
