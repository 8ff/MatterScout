#!/usr/bin/env python3
"""Check the offline Matter PAA snapshot, or reproduce it from its two sources."""

import argparse
import base64
import hashlib
import json
import re
import ssl
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

try:
    from cryptography import x509
    from cryptography.exceptions import InvalidSignature, UnsupportedAlgorithm
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.hazmat.primitives.serialization import Encoding
except ImportError:
    sys.exit("This optional check needs Python 3.11+ and cryptography 42 or newer.")


TRUST = Path(__file__).resolve().parents[1] / "src/native/trust"
BUNDLE = TRUST / "production-paa.bin"
INVENTORY = TRUST / "production-paa.json"
COMMIT = "8f6d27359df5de799ecdf4ff287028dd1c7a59af"
PROJECT = "project-chip/connectedhomeip"
DIRECTORY = "credentials/production/paa-root-certs"
DCL = "https://on.dcl.csa-iot.org/dcl/pki"
VID = x509.ObjectIdentifier("1.3.6.1.4.1.37244.2.1")
PID = x509.ObjectIdentifier("1.3.6.1.4.1.37244.2.2")
EXCLUDED = {
    "97e469d0c50414c26fc701f77e947739098df6a5",  # CSA CD signer, not a PAA
    "9797a42f8d076f23c388804d4d8242d93dd771fd",  # NXP G1, no mirror DER
    "52998677dcf2105e3166c995acf9f2b34f3cb530",  # UEI Development PAA
}
MIRROR_NAME = re.compile(r"dcld_mirror_[a-zA-Z0-9_-]+\.der")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def inspect(der):
    """Check a candidate before accepting its Subject Key Identifier (SKID)."""
    cert = x509.load_der_x509_certificate(der)
    cert.verify_directly_issued_by(cert)
    ext = cert.extensions.get_extension_for_class
    skid = ext(x509.SubjectKeyIdentifier).value.digest
    subject = cert.subject
    name = subject.get_attributes_for_oid(x509.NameOID.COMMON_NAME)
    vids = subject.get_attributes_for_oid(VID)
    vid = vids[0].value if vids else None
    bc = ext(x509.BasicConstraints)
    usage = ext(x509.KeyUsage)
    ku = usage.value
    public = cert.public_key()
    now = datetime.now(UTC)
    require(
        cert.public_bytes(Encoding.DER) == der
        and cert.subject.public_bytes() == cert.issuer.public_bytes()
        and cert.not_valid_before_utc <= now <= cert.not_valid_after_utc
        and cert.signature_algorithm_oid == x509.SignatureAlgorithmOID.ECDSA_WITH_SHA256
        and isinstance(public, ec.EllipticCurvePublicKey)
        and isinstance(public.curve, ec.SECP256R1)
        and bc.critical
        and bc.value.ca
        and bc.value.path_length in (None, 1)
        and usage.critical
        and ku.key_cert_sign
        and ku.crl_sign
        and not (
            ku.content_commitment or ku.key_encipherment
            or ku.data_encipherment or ku.key_agreement
        )
        and len(skid) == 20
        and len(vids) <= 1
        and not subject.get_attributes_for_oid(PID)
        and (vid is None or (re.fullmatch("[0-9A-F]{4}", vid) and 0 < int(vid, 16) < 0xFFF1))
        and len(name) == 1
        and not re.search(r"\b(?:test\w*|dev|development|example)\b", name[0].value, re.I),
        f"Unexpected or expired PAA {subject.rfc4514_string()}",
    )
    return skid, {
        "name": name[0].value,
        "vid": None if vid is None else "0x" + vid,
        "skid": skid.hex(),
        "sha256": hashlib.sha256(der).hexdigest(),
        "expires": cert.not_valid_after_utc.date().isoformat(),
    }


def download(url):
    request = Request(url, headers={"User-Agent": "MatterScout-PAA-review"})
    for attempt in range(3):
        try:
            with urlopen(request, timeout=20) as response:
                require(response.url == url, "Unexpected redirect")
                data = response.read(1_000_001)
                require(len(data) <= 1_000_000, "Unexpected response size")
                return data
        except (URLError, TimeoutError) as error:
            if attempt == 2 or (isinstance(error, HTTPError) and error.code < 500):
                raise
            time.sleep(attempt + 1)


def mirror(filename):
    require(MIRROR_NAME.fullmatch(filename), f"Bad name {filename}")
    url = f"https://raw.githubusercontent.com/{PROJECT}/{COMMIT}/{DIRECTORY}/{filename}"
    return filename, download(url)


def approve(record):
    """Require the same bytes in the specific approved MainNet record."""
    subject, skid, der = record
    key = skid.hex(":").upper()
    url = f"{DCL}/certificates/{quote(subject, safe='=')}/{key}"
    matches = json.loads(download(url))["approvedCertificates"]["certs"]
    require(len(matches) == 1, f"Ambiguous approval for {key}")
    entry = matches[0]
    require(
        entry["subject"] == subject
        and entry["subjectKeyId"] == key
        and entry["isRoot"] is True
        and entry["certificateType"] == "DeviceAttestationPKI"
        and entry["approvals"]
        and not entry["rejects"]
        and ssl.PEM_cert_to_DER_cert(entry["pemCert"]) == der,
        f"MainNet approval mismatch for {key}",
    )


def upstream():
    api = f"https://api.github.com/repos/{PROJECT}/contents/{DIRECTORY}?ref={COMMIT}"
    files = json.loads(download(api))
    require(0 < len(files) < 1000, "Empty or truncated mirror listing")
    names = sorted(f["name"] for f in files if f["name"].endswith(".der"))
    rows = json.loads(download(f"{DCL}/root-certificates"))["approvedRootCertificates"]["certs"]
    approved = {row["subjectKeyId"].replace(":", "").lower(): row["subject"] for row in rows}
    require(len(approved) == len(rows), "Ambiguous MainNet key IDs")
    selected = []
    records = []
    with ThreadPoolExecutor(4) as pool:
        for filename, der in pool.map(mirror, names):
            cert = x509.load_der_x509_certificate(der)
            skid = cert.extensions.get_extension_for_class(x509.SubjectKeyIdentifier).value.digest
            if skid.hex() in EXCLUDED:
                continue
            subject = base64.b64encode(cert.subject.public_bytes()).decode("ascii")
            require(
                approved.get(skid.hex()) == subject,
                f"Missing MainNet approval for {filename}",
            )
            records.append((subject, skid, der))
            selected.append((filename, der))
        list(pool.map(approve, records))
    # Future DCL entries cannot silently expand the pinned trust set.
    unknown = approved.keys() - EXCLUDED - {skid.hex() for _, skid, _ in records}
    for skid in sorted(unknown):
        print(f"MainNet root outside the pinned mirror, skipped: {skid}", file=sys.stderr)
    return selected


def offline():
    data = BUNDLE.read_bytes()
    offset = 0
    for row in json.loads(INVENTORY.read_bytes())["roots"]:
        require(MIRROR_NAME.fullmatch(row["source"]), "Invalid mirror filename")
        cutoff = offset + 22
        require(cutoff <= len(data), "Incomplete record header")
        size = int.from_bytes(data[offset + 20 : cutoff], "big")
        require(size and cutoff + size <= len(data), "Incomplete DER")
        yield row["source"], data[cutoff : cutoff + size]
        offset = cutoff + size
    require(offset == len(data), "Unindexed bytes in snapshot")


def snapshot(records):
    roots = {}
    for filename, der in records:
        skid, meta = inspect(der)
        require(skid.hex() not in EXCLUDED, f"Excluded root in {filename}")
        require(skid not in roots, f"Duplicate key ID in {filename}")
        roots[skid] = (der, {**meta, "source": filename})
    ikea = (TRUST / "ikea-paa-g1.der").read_bytes()
    require(any(der == ikea for der, _ in roots.values()), "Missing the original IKEA PAA")
    bundle = bytearray()
    inventory = []
    for skid, (der, meta) in sorted(roots.items()):
        bundle.extend(skid + len(der).to_bytes(2, "big") + der)
        inventory.append(meta)
    manifest = {
        "connectedhomeip_commit": COMMIT,
        "bundle_sha256": hashlib.sha256(bundle).hexdigest(),
        "roots": inventory,
    }
    return bytes(bundle), (json.dumps(manifest, indent=2) + "\n").encode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--upstream", action="store_true", help="also compare both public sources")
    mode.add_argument("--write", action="store_true", help="regenerate from both public sources")
    args = parser.parse_args()
    if args.write:
        data, metadata = snapshot(upstream())
        with TemporaryDirectory(dir=TRUST) as stage:
            staged = [(Path(stage) / f.name, f) for f in (BUNDLE, INVENTORY)]
            for (temporary, _), raw in zip(staged, (data, metadata)):
                temporary.write_bytes(raw)
            for temporary, filename in staged:
                temporary.replace(filename)
    else:
        data, metadata = snapshot(offline())
        require(data == BUNDLE.read_bytes(), "Incorrect key ID or order")
        require(metadata == INVENTORY.read_bytes(), "Inventory does not match the snapshot")
        if args.upstream:
            require(
                (data, metadata) == snapshot(upstream()),
                "Public sources differ from snapshot",
            )
    count = len(json.loads(metadata)["roots"])
    print(f"{count} roots, SHA-256 {hashlib.sha256(data).hexdigest()}")


if __name__ == "__main__":
    try:
        main()
    except (
        ValueError, OSError, KeyError, x509.ExtensionNotFound,
        InvalidSignature, UnsupportedAlgorithm,
    ) as error:
        sys.exit(f"PAA check failed: {error}")
