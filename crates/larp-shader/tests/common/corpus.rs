use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn root() -> Option<PathBuf> {
    std::env::var_os("LARP_SHADER_CORPUS_DIR").filter(|path| !path.is_empty()).map(PathBuf::from)
}

pub fn files(root: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    fn visit(root: &Path, dir: &Path, found: &mut BTreeMap<String, PathBuf>) -> io::Result<()> {
        for entry in dir.read_dir()? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                visit(root, &path, found)?;
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "cdxil") {
                let name = path.strip_prefix(root).unwrap().iter()
                    .map(|part| part.to_str().filter(|part| !part.contains('\\')).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "expected a portable UTF-8 corpus filename")
                    }))
                    .collect::<io::Result<Vec<_>>>()?.join("/");
                found.insert(name, path);
            }
        }
        Ok(())
    }
    let mut found = BTreeMap::new();
    visit(root, root, &mut found)?;
    Ok(found)
}

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "larp-corpus-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
