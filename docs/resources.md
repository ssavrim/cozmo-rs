# Resources, firmware and face data

## What `cozmo resources prepare` checks

**No signature is verified.** The checks are:

| Check | What it means | On failure |
| --- | --- | --- |
| APK certificate | Anki's certificate is *present* in `META-INF/`. It is public and can be copied into a modified APK. | Refused unless `--allow-other-signer` |
| APK hash | The APK is the reference package. | Warning |
| OBB hash | The OBB, where the resources come from, is the reference one. | Warning |
| Version code | The version *declared* by the XAPK manifest or the OBB file name is 1204. Values out of range are always refused. | Refused unless `--allow-other-version` |

The command prints the resulting manifest, also saved as
`resources-manifest.json`:

- `apk_certificate_sha256`: hash of the certificate found in the APK (named
  `signer_sha256` by earlier versions, which is still read);
- `apk_signature_verified`: always `false`;
- `obb_matches_reference`: only when `true` are the extracted resources known to
  be the original ones;
- `warnings`: every check that did not pass.

Use packages from a source that you trust. `cozmo resources verify` detects
changes made *after* preparation; it says nothing about the origin of the files.

## Extraction limits

- 2 GiB of disk per preparation, XAPK members and extracted files together;
- 1 GiB per archive entry, 128 MiB for the engine library read from the APK;
- 100,000 entries per archive; two entries of one archive with the same name or
  the same target file are refused;
- 1 MiB for the manifests.

## Firmware images

`cozmo firmware signature` checks the shape of the header: an integer `version`,
and `wifiSig`, `rtipSig` and `bodySig` of 40 hexadecimal digits. It does not
verify them against the content.

During an update, the transfer advances only on a result with status 0 for the
chunk being waited for, and ends only on status 10 for the final chunk
(65535). Other chunks' results are ignored, and any other status aborts. This
has been tested against a simulated peer, not against a robot.

## Face data

Enrolled faces are biometric data. They are stored under
`~/.local/share/cozmo-rs/faces`, or `$COZMO_RS_FACE_DIR`; without either `HOME`
or that variable there is no default location.

Each sample is a directory with a random identifier holding `name.txt` and
`descriptor.bin` (an LBPH histogram, which is still personal data). The face
image is kept only with `FaceRegistry::enroll_keeping_image`. On Unix,
directories are created with mode `0700` and files with `0600`; a more
permissive root is restricted before anything is written. Data is not encrypted.

Samples enrolled by earlier versions (`name.txt` and `face.png`) are still
loaded, and their image stays on disk until they are removed.

`FaceRegistry::list`, `remove` and `clear` list and delete samples. There is no
automatic expiry; the registry holds at most 256 samples. Loading ignores
directories not named like an identifier, and fails on a symlink or an oversized
file inside a sample.

### Identification threshold

A face is given the name of the closest sample when the chi-square distance
between their descriptors is below 60 (0 means identical, 256 is the maximum).
The threshold has not been calibrated and the false accept rate is unknown: a
person who never enrolled can be identified as someone else, more likely with
many samples, similar lighting or poor images. Do not use identification for
authentication or to authorize any action.
