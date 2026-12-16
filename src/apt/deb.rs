use std::io::{Cursor, Read};
use std::pin::Pin;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use libflate::gzip::Decoder;
use md5::Md5;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};
use sha1::Sha1;
use sha2::{Sha256, Sha512};
use tar_codec::{Archive, Member, MemberPayload, TarArchive};

use crate::{
    package::{Data, Package},
    utils::{Arch, Digest, ReleaseChannel, hashsum},
};

static ARCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"Architecture: (\w+)"#).unwrap());

/// Debian package (.deb)
#[derive(Serialize, Deserialize, Debug)]
pub struct DebianPackage {
    pub control: String,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    pub sha512: String,
    pub size: usize,
    pub filename: String,
}

impl DebianPackage {
    /// Create a new Debian package from a package.
    ///
    /// Also sets metadata of the package.
    pub async fn from_package(package: &Package, channel: &ReleaseChannel) -> Result<Self> {
        // Create the debian package from the metadata if it is present.
        if let Data::Metadata(metadata) = package.data() {
            let package: DebianPackage = from_str(&metadata)?;

            return Ok(package);
        }

        let Data::Package(data) = package.data() else {
            bail!("Package data is not available");
        };

        let control = read_control_file(&data)
            .await
            .context("Error occurred while parsing the debian control file from package")?
            .trim_end()
            .to_owned();
        let filename = format!(
            "pool/{channel}/{}/{}",
            package.version(),
            package.file_name()
        );

        let size = data.len();
        let md5 = hashsum::<Md5>(&data);
        let sha1 = hashsum::<Sha1>(&data);

        let sha256 = if let Some(Digest::Sha256(digest)) = package.digest() {
            digest.clone()
        } else {
            hashsum::<Sha256>(&data)
        };

        let sha512 = hashsum::<Sha512>(&data);

        let deb = Self {
            control,
            md5,
            sha1,
            sha256,
            sha512,
            size,
            filename,
        };

        let metadata = to_string(&deb)?;
        package.set_metadata(metadata);

        Ok(deb)
    }

    /// Get the architecture for which the package is built for.
    pub fn get_arch(&self) -> Option<Arch> {
        ARCH.captures(&self.control)
            .unwrap()
            .get(1)
            .unwrap()
            .as_str()
            .parse()
            .ok()
    }
}

async fn read_control_file(data: &[u8]) -> Result<String> {
    let mut archive = ar::Archive::new(data);

    while let Some(entry_result) = archive.next_entry() {
        let mut entry = entry_result?;
        let header = entry.header();
        let name = String::from_utf8_lossy(header.identifier());
        if name == "control.tar.gz" {
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;

            // Un-compress the control.tar.gz
            let mut decoder = Decoder::new(&data[..])?;
            let mut data = Vec::new();
            decoder.read_to_end(&mut data)?;

            return read_control_from_tar(data).await;
        }
    }

    bail!("Control file not found");
}

/// Read the `control` file from an uncompressed control.tar archive.
///
/// The future is boxed as `Send + 'static` over owned data: proving `Send` for
/// tar-codec's lending payload futures otherwise trips rustc's higher-ranked
/// lifetime limitation once this is awaited inside an axum handler.
fn read_control_from_tar(data: Vec<u8>) -> Pin<Box<dyn Future<Output = Result<String>> + Send>> {
    Box::pin(async move {
        let mut members = TarArchive::new(Cursor::new(data)).members();

        while let Some(member) = members.next().await? {
            let Member::File {
                metadata,
                size,
                mut payload,
                ..
            } = member
            else {
                continue;
            };

            if metadata.path != "./control" && metadata.path != "control" {
                continue;
            }

            let mut control = Vec::with_capacity(size as usize);
            let mut chunk = Vec::new();
            while payload.next_chunk(&mut chunk, 8192).await? {
                control.extend_from_slice(&chunk);
            }

            return Ok(String::from_utf8(control)?);
        }

        bail!("Control file not found");
    })
}

#[cfg(test)]
mod tests {
    use std::fs::read;

    use super::*;
    use crate::package::tests::package;

    #[tokio::test]
    async fn test_parsing() {
        let package = package("OpenBangla-Keyboard_2.0.0-ubuntu20.04.deb");
        let data = read("data/OpenBangla-Keyboard_2.0.0-ubuntu20.04.deb").unwrap();
        package.set_package_data(data);

        let deb = DebianPackage::from_package(&package, &ReleaseChannel::Stable)
            .await
            .unwrap();
        assert_eq!(deb.get_arch(), Some(Arch::Amd64));
    }

    #[tokio::test]
    #[should_panic]
    async fn test_without_data() {
        let package = package("OpenBangla-Keyboard_2.0.0-ubuntu20.04.deb");

        let _ = DebianPackage::from_package(&package, &ReleaseChannel::Stable)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_loading_from_metadata() {
        let package = package("OpenBangla-Keyboard_2.0.0-ubuntu20.04.deb");
        let data = read("data/OpenBangla-Keyboard_2.0.0-ubuntu20.04.deb").unwrap();
        package.set_package_data(data);

        let _ = DebianPackage::from_package(&package, &ReleaseChannel::Stable)
            .await
            .unwrap();

        // The package data should have been replaced by the metadata
        assert!(matches!(package.data(), Data::Metadata(_)));

        let _ = DebianPackage::from_package(&package, &ReleaseChannel::Stable)
            .await
            .unwrap();
    }
}
