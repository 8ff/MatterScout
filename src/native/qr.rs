//! Decode an uploaded Matter label without writing the image or setup code to disk.
//! Image parsing is an optional input method. A decoder timeout or crash must
//! leave the Matter controller, subscriptions and ongoing timers running.
use std::{
    io::{self, Cursor, IsTerminal, Read, Write},
    process::{Command, ExitCode, Stdio},
};

use image::{ImageFormat, ImageReader, Limits};
use zeroize::Zeroizing;

use super::bluetooth;

pub(super) const MAX_PHOTO: usize = 8 * 1024 * 1024;
const MAX_PIXELS: u64 = 25_000_000;
const MAX_SIDE: u32 = 8192;
const SCAN_SIDE: u32 = 1600;

pub(super) fn decode(photo: &[u8]) -> Option<Zeroizing<String>> {
    let format = image::guess_format(photo).ok()?;
    if !matches!(format, ImageFormat::Jpeg | ImageFormat::Png) {
        return None;
    }
    let reader = || {
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(128 * 1024 * 1024);
        let mut image = ImageReader::with_format(Cursor::new(photo), format);
        image.limits(limits);
        image
    };
    let (w, h) = reader().into_dimensions().ok()?;
    if w.min(h) < 32 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let gray = reader().decode().ok()?.into_luma8();
    let gray = if w.max(h) > SCAN_SIDE {
        image::DynamicImage::ImageLuma8(gray)
            .thumbnail(SCAN_SIDE, SCAN_SIDE)
            .into_luma8()
    } else {
        gray
    };
    let mut image = rqrr::PreparedImage::prepare(gray);
    let mut result = None;
    for grid in image.detect_grids() {
        let mut bytes = Zeroizing::new(Vec::new());
        if grid.decode_to(&mut *bytes).is_err() || !bytes.starts_with(b"MT:") {
            continue;
        }
        // A picture containing more than one Matter label is ambiguous.
        if result.is_some() || bytes.len() > 1024 {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        if !bluetooth::valid_setup(text) {
            return None;
        }
        result = Some(Zeroizing::new(text.to_owned()));
    }
    result
}

// Stdin and stdout are private pipes to the HTTP worker. No filenames, setup
// data or photos in program arguments, environment variables or diagnostics.
pub(crate) fn decode_worker() -> ExitCode {
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return ExitCode::FAILURE;
    }
    let mut data = Zeroizing::new(Vec::new());
    if io::stdin()
        .take(MAX_PHOTO as u64 + 1)
        .read_to_end(&mut data)
        .is_ok()
        && data.len() <= MAX_PHOTO
        && let Some(text) = decode(&data)
        && io::stdout().write_all(text.as_bytes()).is_ok()
    {
        return ExitCode::SUCCESS;
    }
    ExitCode::FAILURE
}

pub(super) fn read(photo: &[u8]) -> Option<Zeroizing<String>> {
    if photo.is_empty() || photo.len() > MAX_PHOTO {
        return None;
    }
    // Both utilities are already required by the Linux gateway. The child
    // gets a separate memory budget, no core dumps and a hard time bound.
    let mut child = Command::new("timeout")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .args([
            "--kill-after=1s",
            "15s",
            "prlimit",
            "--as=402653184",
            "--cpu=12",
            "--core=0",
            "--",
        ])
        .arg(std::env::current_exe().ok()?)
        .arg("decode-qr")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(photo).is_ok());
    let output = child.wait_with_output().ok()?;
    let data = Zeroizing::new(output.stdout);
    if !written || !output.status.success() || data.len() > 1024 {
        return None;
    }
    let text = std::str::from_utf8(&data).ok()?;
    (text.starts_with("MT:") && bluetooth::valid_setup(text))
        .then(|| Zeroizing::new(text.to_owned()))
}

#[cfg(test)]
pub(super) use tests::sample;

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma, imageops};
    use matter_commissioning::{
        CommissioningFlow, DiscoveryCapabilities, Discriminator, Passcode, SetupPayload, encode_qr,
    };
    use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};

    fn setup(vendor: u16) -> String {
        encode_qr(&SetupPayload {
            version: 0,
            vendor_id: Some(vendor),
            product_id: Some(21),
            commissioning_flow: CommissioningFlow::Standard,
            discovery_capabilities: DiscoveryCapabilities::BLE,
            discriminator: Discriminator::new(0x123).unwrap(),
            passcode: Passcode::new(20_202_021).unwrap(),
        })
        .unwrap()
    }

    fn label(text: &str, scale: u32) -> GrayImage {
        let mut tmp = vec![0; Version::MAX.buffer_len()];
        let mut buf = tmp.clone();
        let code = QrCode::encode_text(
            text,
            &mut tmp,
            &mut buf,
            QrCodeEcc::Medium,
            Version::MIN,
            Version::MAX,
            None,
            true,
        )
        .unwrap();
        let size = scale * (code.size() as u32 + 8);
        GrayImage::from_fn(size, size, |x, y| {
            let dark = code.get_module((x / scale) as i32 - 4, (y / scale) as i32 - 4);
            Luma([if dark { 0 } else { 255 }])
        })
    }

    fn encode(img: &GrayImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    pub(in crate::native) fn sample() -> (String, Vec<u8>) {
        let text = setup(0x117c);
        let jpeg = encode(&label(&text, 12), ImageFormat::Jpeg);
        (text, jpeg)
    }

    #[test]
    fn png_rotated_jpeg_and_large_photo_produce_the_same_setup() {
        let text = setup(0x1234);
        let pic = label(&text, 8);
        let mut wide = GrayImage::from_pixel(2000, 1000, Luma([255]));
        imageops::replace(&mut wide, &pic, 670, 410);
        for bytes in [
            encode(&pic, ImageFormat::Png),
            encode(&imageops::rotate90(&pic), ImageFormat::Jpeg),
            encode(&wide, ImageFormat::Jpeg),
        ] {
            let result = decode(&bytes).expect("Expected one Matter QR label");
            assert!(result.as_str() == text);
        }
    }

    #[test]
    fn damaged_unrelated_and_multiple_labels_never_choose_a_device() {
        let valid = label(&setup(0x117c), 6);
        let mut pair = GrayImage::new(2 * valid.width(), valid.height());
        imageops::replace(&mut pair, &valid, 0, 0);
        imageops::replace(&mut pair, &valid, i64::from(valid.width()), 0);
        let mut truncated = encode(&valid, ImageFormat::Jpeg);
        truncated.truncate(42);
        for bytes in [
            truncated,
            encode(&pair, ImageFormat::Png),
            encode(&label("https://example.invalid/", 6), ImageFormat::Png),
            encode(&label("MT:NOT-A-PAYLOAD", 6), ImageFormat::Png),
            encode(&GrayImage::new(8193, 40), ImageFormat::Png),
        ] {
            assert!(decode(&bytes).is_none());
        }
    }
}
