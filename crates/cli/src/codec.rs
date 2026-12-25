//! Cisco's OpenH264 library: download on request, check and load.
//!
//! Its licence (`codec/BINARY_LICENSE.txt`) wants the library to come from Cisco
//! straight to the user's machine, so this program neither contains nor ships it.
#[cfg(any(feature = "source-h264", not(feature = "cisco-h264")))]
use openh264::OpenH264API;
use std::fmt;

pub const ATTRIBUTION: &str = "OpenH264 Video Codec provided by Cisco Systems, Inc.";

#[cfg_attr(any(feature = "source-h264", not(feature = "cisco-h264")), allow(dead_code))]
#[derive(Debug)]
pub enum Problem {
    /// Cisco publishes no library for this system, or this build cannot load one.
    Unsupported,
    Missing,
    Unusable(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("no H.264 codec for this system; MJPEG only"),
            Self::Missing => f.write_str("no H.264 codec, so MJPEG only; to get it: open-ipcam get-codec"),
            Self::Unusable(e) => write!(f, "H.264 codec refused, so MJPEG only: {e}"),
        }
    }
}

#[cfg(feature = "source-h264")]
pub fn load() -> Result<OpenH264API, Problem> {
    Ok(OpenH264API::from_source())
}
#[cfg(feature = "source-h264")]
pub fn get(_yes: bool) -> Result<(), String> {
    Err("this build already contains the encoder".into())
}

#[cfg(not(any(feature = "source-h264", feature = "cisco-h264")))]
pub fn load() -> Result<OpenH264API, Problem> {
    Err(Problem::Unsupported)
}
#[cfg(not(any(feature = "source-h264", feature = "cisco-h264")))]
pub fn get(_yes: bool) -> Result<(), String> {
    Err("this build cannot use Cisco's codec".into())
}

#[cfg(all(feature = "cisco-h264", not(feature = "source-h264")))]
pub use cisco::{get, load};

#[cfg(all(feature = "cisco-h264", not(feature = "source-h264")))]
mod cisco {
    use super::{ATTRIBUTION, Problem};
    use openh264::OpenH264API;
    use sha2::{Digest, Sha256};
    use std::{
        fs::File,
        io::{self, IsTerminal, Read, Write},
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    const HOST: &str = "https://ciscobinary.openh264.org";
    const LICENSE: &str = include_str!("codec/BINARY_LICENSE.txt");
    /// The libraries are below 2 MB, packed below 1 MB.
    const MAX_BYTES: u64 = 8 << 20;

    struct Library {
        file: &'static str,
        sha256: &'static str,
    }

    /// A build linked statically with musl cannot load libraries, hence `gnu`.
    const LIBRARY: Option<Library> =
        if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64")) {
            Some(Library {
                file: "libopenh264-2.7.0-linux64.8.so",
                sha256: "1522f873a482923c5ec018a4415e1866898197528828c50f90fd300c94620df3",
            })
        } else if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "aarch64")) {
            Some(Library {
                file: "libopenh264-2.7.0-linux-arm64.8.so",
                sha256: "9ac664b0154fd0868491c2a904397b8a05779874c0603b8b1f16ad15de1ffd82",
            })
        } else if cfg!(all(windows, target_arch = "x86_64")) {
            Some(Library {
                file: "openh264-2.7.0-win64.dll",
                sha256: "0ef5e7f3b38753b15c13afa0418d4d7805fa228e6adfd3e425bbf758cff1c288",
            })
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some(Library {
                file: "libopenh264-2.7.0-mac-arm64.dylib",
                sha256: "2e1ae3cd10c08328ca03a1f304fd2a1a2a7e5658c6d5a8582101a963f7995ef0",
            })
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            Some(Library {
                file: "libopenh264-2.7.0-mac-x64.dylib",
                sha256: "31d38bcbe9348e9b44ca38dd08fa1e2af79ffce6521276449ef05e3cd39136f4",
            })
        } else {
            None
        };

    fn path(lib: &Library) -> Result<PathBuf, String> {
        crate::settings::data_dir().map(|d| d.join(lib.file)).ok_or_else(|| "no home directory".into())
    }

    fn matches(data: &[u8], sha256: &str) -> bool {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect::<String>() == sha256
    }

    pub fn load() -> Result<OpenH264API, Problem> {
        let lib = LIBRARY.ok_or(Problem::Unsupported)?;
        let path = path(&lib).map_err(Problem::Unusable)?;
        load_from(&path, lib.sha256)
    }

    fn load_from(path: &Path, sha256: &str) -> Result<OpenH264API, Problem> {
        let bad = |e: &dyn std::fmt::Display| Problem::Unusable(format!("{}: {e}", path.display()));
        let mut file = match open_shut(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Problem::Missing),
            Err(e) => return Err(bad(&e)),
        };
        let mut data = Vec::new();
        (&mut file).take(MAX_BYTES).read_to_end(&mut data).map_err(|e| bad(&e))?;
        if !matches(&data, sha256) {
            return Err(bad(&"not the file that Cisco published; to replace it: open-ipcam get-codec"));
        }
        let checked = Checked::new(path, file, &data).map_err(|e| bad(&e))?;
        // SAFETY: the content is exactly the library from Cisco that these
        // bindings were made for, on the system that it was built for.
        unsafe { OpenH264API::from_blob_path_unchecked(checked.path()) }.map_err(|e| bad(&e))
    }

    /// Opens the library so that, where the system can do it, nobody changes it
    /// between the check and the loading.
    fn open_shut(path: &Path) -> io::Result<File> {
        let mut o = File::options();
        o.read(true);
        #[cfg(windows)]
        {
            const FILE_SHARE_READ: u32 = 1;
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, FILE_SHARE_READ);
        }
        o.open(path)
    }

    /// Linux loads the very bytes that were checked, from a sealed copy in memory.
    #[cfg(target_os = "linux")]
    struct Checked(File);

    #[cfg(target_os = "linux")]
    impl Checked {
        fn new(_path: &Path, _file: File, data: &[u8]) -> io::Result<Self> {
            use std::os::fd::{AsRawFd, FromRawFd};
            let create = |flags| {
                // SAFETY: a valid C string; the result is checked below.
                unsafe {
                    libc::memfd_create(
                        c"openh264".as_ptr(),
                        libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING | flags,
                    )
                }
            };
            // Kernels before 6.3 do not know the flag and need none.
            let mut fd = create(libc::MFD_EXEC);
            if fd < 0 {
                fd = create(0);
            }
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a new descriptor that nothing else owns.
            let mut memory = unsafe { File::from_raw_fd(fd) };
            memory.write_all(data)?;
            let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
            // SAFETY: no pointers involved.
            if unsafe { libc::fcntl(memory.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(memory))
        }
        fn path(&self) -> PathBuf {
            use std::os::fd::AsRawFd;
            format!("/proc/self/fd/{}", self.0.as_raw_fd()).into()
        }
    }

    /// Windows keeps the file closed to writing, renaming and deleting while it is
    /// open here. macOS has no such lock, so there nobody but this user and root
    /// may be able to touch the file.
    #[cfg(not(target_os = "linux"))]
    struct Checked {
        path: PathBuf,
        _file: File,
    }

    #[cfg(not(target_os = "linux"))]
    impl Checked {
        fn new(path: &Path, file: File, _data: &[u8]) -> io::Result<Self> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                // SAFETY: geteuid has no preconditions and cannot fail.
                let me = unsafe { libc::geteuid() };
                let dir = path.parent().unwrap_or(path);
                for m in [file.metadata()?, std::fs::metadata(dir)?] {
                    if m.mode() & 0o022 != 0 || (m.uid() != me && m.uid() != 0) {
                        return Err(io::Error::other("other users could change this file or its folder"));
                    }
                }
            }
            Ok(Self { path: path.into(), _file: file })
        }
        fn path(&self) -> &Path {
            &self.path
        }
    }

    /// Shows the notice and, if the user agrees, downloads the library from Cisco.
    pub fn get(yes: bool) -> Result<(), String> {
        let lib =
            LIBRARY.ok_or("Cisco publishes no OpenH264 library that this program can use on this system")?;
        let path = path(&lib)?;
        let url = format!("{HOST}/{}.bz2", lib.file);
        let there = load().is_ok();
        // No download unless the notice could be shown.
        let mut out = io::stdout().lock();
        writeln!(out, "{ATTRIBUTION}\n\n{}\n\nFrom: {url}\nTo:   {}", LICENSE.trim_end(), path.display())
            .and_then(|()| {
                writeln!(out, "Switch it on or off with `h264 = true` or `false` in the configuration.")
            })
            .and_then(|()| out.flush())
            .map_err(|e| format!("cannot show the licence: {e}"))?;
        drop(out);
        if there {
            println!("It is already there and intact.");
            return Ok(());
        }
        if !yes && !confirm()? {
            println!("Nothing downloaded.");
            return Ok(());
        }
        let packed = download(&url).map_err(|e| format!("{url}: {e}"))?;
        let data = unpack(&packed).map_err(|e| format!("{url}: {e}"))?;
        if !matches(&data, lib.sha256) {
            return Err(format!("{url}: not the expected file; nothing was installed"));
        }
        install(&path, &data).map_err(|e| format!("{}: {e}", path.display()))?;
        load().map_err(|e| e.to_string())?;
        println!("Installed. Restart open-ipcam if it is running.");
        Ok(())
    }

    fn confirm() -> Result<bool, String> {
        if !io::stdin().is_terminal() {
            return Err("nobody to ask; add --yes if you accept the terms above".into());
        }
        print!("Accept these terms and download? [y/N] ");
        let mut answer = String::new();
        io::stdout().flush().and_then(|()| io::stdin().read_line(&mut answer)).map_err(|e| e.to_string())?;
        Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
    }

    fn download(url: &str) -> Result<Vec<u8>, ureq::Error> {
        // Far less to build than aws-lc-rs, and nothing here is secret.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(120)))
            .tls_config(tls)
            .build()
            .into();
        agent.get(url).call()?.body_mut().with_config().limit(MAX_BYTES).read_to_vec()
    }

    fn unpack(packed: &[u8]) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        bzip2::read::BzDecoder::new(packed).take(MAX_BYTES + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_BYTES {
            return Err(io::Error::other("larger than expected"));
        }
        Ok(data)
    }

    /// Never leaves a partial file under the final name.
    fn install(path: &Path, data: &[u8]) -> Result<(), String> {
        let dir = path.parent().ok_or("no folder")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let temporary = dir.join(format!(".{}.part", crate::settings::random_uuid()?));
        let mut o = File::options();
        o.write(true).create_new(true);
        // Readable by the service user when root installs it.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o644);
        let written = o
            .open(&temporary)
            .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()))
            .and_then(|()| std::fs::rename(&temporary, path));
        written.map_err(|e| {
            let _ = std::fs::remove_file(&temporary);
            e.to_string()
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_the_known_file_is_loaded() {
            let dir = std::env::temp_dir().join(crate::settings::random_uuid().unwrap());
            let path = dir.join("lib");
            let sha256 = LIBRARY.map_or("", |l| l.sha256);
            assert!(matches!(load_from(&path, sha256), Err(Problem::Missing)));
            install(&path, b"something else").unwrap();
            assert!(
                matches!(load_from(&path, sha256), Err(Problem::Unusable(e)) if e.contains("not the file"))
            );
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file stays");
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn unpacking_is_bounded() {
            use bzip2::{Compression, read::BzEncoder};
            let pack = |n: u64| {
                let mut v = Vec::new();
                BzEncoder::new(io::repeat(0).take(n), Compression::fast()).read_to_end(&mut v).unwrap();
                v
            };
            assert_eq!(unpack(&pack(1000)).unwrap(), [0; 1000]);
            assert!(unpack(&pack(MAX_BYTES * 4)).is_err());
            assert!(unpack(b"not bzip2").is_err());
        }

        #[test]
        fn the_required_text_is_there() {
            assert!(LICENSE.contains(ATTRIBUTION) && LICENSE.contains("MPEG LA"));
        }
    }
}
