//! A spanned ZIP uses disk-relative offsets in both its central directory and
//! its end records. Translate just the directory of a private, seekable copy.
//! Payloads stay untouched, including encrypted members, which still go
//! through the regular ZIP reader, password prompt, and integrity checks.
use super::*;
use std::io::{BufReader, BufWriter, SeekFrom};

const BAD: &str = "Invalid split ZIP directory.";

fn word(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}
fn dword(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}
fn qword(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

// starts includes the end of the last disk. Reject offsets that point into
// a different disk, even when the concatenated offset would be in bounds.
fn absolute(starts: &[u64], disk: u32, offset: u64) -> Result<u64> {
    let (&start, following) = starts
        .get(disk as usize..)
        .and_then(|s| s.split_first())
        .context(BAD)?;
    let address = start.checked_add(offset).context(BAD)?;
    ensure!(following.first().is_some_and(|&end| address < end), BAD);
    Ok(address)
}

pub(super) fn open(job: &Job, selected: &File, filename: &str, staging: &Path) -> Result<fs::File> {
    let parent = selected.parent().context("Cannot locate ZIP volumes.")?;
    let (base, ext) = filename.rsplit_once('.').context(BAD)?;
    let from_first = ext.eq_ignore_ascii_case("z01");
    let upper = ext.starts_with('Z');
    let last = if from_first {
        parent.child(format!("{base}.{}", if upper { "ZIP" } else { "zip" }))
    } else {
        selected.clone()
    };
    let mut input = multipart::volume(job, &last, staging)?.context("Missing final ZIP volume.")?;
    let length = input.metadata()?.len();
    // EOCD, its maximum comment, and a possible ZIP64 locator.
    let mut tail = vec![0; length.min(22 + u16::MAX as u64 + 20) as usize];
    let start = length - tail.len() as u64;
    input.seek(SeekFrom::Start(start))?;
    input.read_exact(&mut tail)?;
    input.rewind()?;
    let end = tail.windows(22).enumerate().rposition(|(i, w)| {
        w.starts_with(b"PK\x05\x06") && i + 22 + word(w, 20) as usize == tail.len()
    });
    let Some(end) = end else {
        ensure!(!from_first, BAD);
        return Ok(input);
    };
    let eocd = &tail[end..];
    let locator = end
        .checked_sub(20)
        .map(|i| &tail[i..end])
        .filter(|r| r.starts_with(b"PK\x06\x07"));
    let count = locator.map_or_else(|| word(eocd, 4) as u32 + 1, |r| dword(r, 16));
    if count <= 1 {
        ensure!(!from_first, "The ZIP file is not part of this volume set.");
        return Ok(input);
    }
    let mut joined = tempfile::tempfile_in(staging)?;
    let mut starts = vec![0];
    for number in 1..count {
        let letter = if upper { 'Z' } else { 'z' };
        let name = format!("{base}.{letter}{number:02}");
        let part = parent.child(&name);
        let source = multipart::volume(job, &part, staging)?
            .with_context(|| format!("Missing ZIP volume “{name}”."))?;
        job.tracker.begin(&part, source.metadata()?.len(), false);
        job.stream(source, &mut joined)?;
        starts.push(joined.stream_position()?);
    }
    let end_at = joined.stream_position()? + start + end as u64;
    job.tracker.begin(&last, length, false);
    job.stream(input, &mut joined)?;
    starts.push(joined.stream_position()?);
    let (entries, size, offset) = directory_info(&mut joined, &starts, end_at, eocd, locator)?;
    joined.seek(SeekFrom::Start(offset))?;
    let mut directory = BufWriter::new(tempfile::tempfile_in(staging)?);
    let mut reader = BufReader::new(&mut joined).take(size);
    for _ in 0..entries {
        job.check()?;
        translate(&mut reader, &mut directory, &starts, offset)?;
    }
    ensure!(reader.limit() == 0, BAD);
    let size = directory.stream_position()?;
    directory.rewind()?;
    joined.seek(SeekFrom::Start(offset))?;
    job.stream(directory.get_mut(), &mut joined)?;
    let footer = end_records(entries, size, offset, joined.stream_position()?);
    joined.write_all(&footer)?;
    let len = joined.stream_position()?;
    joined.set_len(len)?;
    joined.rewind()?;
    Ok(joined)
}

fn directory_info(
    joined: &mut fs::File,
    starts: &[u64],
    end_at: u64,
    eocd: &[u8],
    locator: Option<&[u8]>,
) -> Result<(u64, u64, u64)> {
    let (entries, size, offset, end_directory) = if let Some(record) = locator {
        let at = absolute(starts, dword(record, 4), qword(record, 8))?;
        let mut footer = [0; 56];
        joined.seek(SeekFrom::Start(at))?;
        joined.read_exact(&mut footer)?;
        ensure!(
            footer.starts_with(b"PK\x06\x06")
                && qword(&footer, 4) >= 44
                && at
                    .checked_add(qword(&footer, 4))
                    .and_then(|v| v.checked_add(32))
                    == Some(end_at),
            BAD
        );
        (
            qword(&footer, 32),
            qword(&footer, 40),
            absolute(starts, dword(&footer, 20), qword(&footer, 48))?,
            at,
        )
    } else {
        (
            word(eocd, 10) as u64,
            dword(eocd, 12) as u64,
            absolute(starts, word(eocd, 6) as u32, dword(eocd, 16) as u64)?,
            end_at,
        )
    };
    ensure!(
        offset.checked_add(size) == Some(end_directory) && entries <= size / 46,
        BAD
    );
    Ok((entries, size, offset))
}

fn end_records(entries: u64, size: u64, offset: u64, at: u64) -> [u8; 98] {
    // Always use ZIP64 for the private directory so joining disks can cross
    // the 4 GiB offset limit even if each individual disk is much smaller.
    let mut footer = [0; 98];
    footer[..4].copy_from_slice(b"PK\x06\x06");
    footer[4] = 44;
    footer[12] = 45;
    footer[14] = 45;
    footer[24..32].copy_from_slice(&entries.to_le_bytes());
    footer[32..40].copy_from_slice(&entries.to_le_bytes());
    footer[40..48].copy_from_slice(&size.to_le_bytes());
    footer[48..56].copy_from_slice(&offset.to_le_bytes());
    footer[56..60].copy_from_slice(b"PK\x06\x07");
    footer[64..72].copy_from_slice(&at.to_le_bytes());
    footer[72] = 1;
    footer[76..80].copy_from_slice(b"PK\x05\x06");
    footer[84..96].fill(0xff);
    footer
}

fn bytes(reader: &mut impl Read, len: u16) -> Result<Vec<u8>> {
    let mut bytes = vec![0; usize::from(len)];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

// APPNOTE 4.3.12 and 4.5.3. ZIP64 fields are present in order only when the
// corresponding classic field is saturated. Preserve unrelated extensions
// (notably WinZip AES parameters and Unicode names) byte-for-byte.
fn translate(
    reader: &mut impl Read,
    output: &mut impl Write,
    starts: &[u64],
    directory_at: u64,
) -> Result<()> {
    let mut header = [0; 46];
    reader.read_exact(&mut header)?;
    ensure!(header.starts_with(b"PK\x01\x02"), BAD);
    let name = bytes(reader, word(&header, 28))?;
    let extra = bytes(reader, word(&header, 30))?;
    let comment = bytes(reader, word(&header, 32))?;
    let mut preserved = Vec::new();
    let mut zip64 = None;
    let mut rest = extra.as_slice();
    while !rest.is_empty() {
        ensure!(rest.len() >= 4, BAD);
        let len = 4 + word(rest, 2) as usize;
        let (field, following) = rest.split_at_checked(len).context(BAD)?;
        if word(field, 0) == 1 {
            ensure!(zip64.replace(&field[4..]).is_none(), BAD);
        } else {
            preserved.extend_from_slice(field);
        }
        rest = following;
    }
    let mut extra64 = zip64.unwrap_or_default();
    let mut extended = Vec::new();
    for index in [24, 20] {
        if dword(&header, index) == u32::MAX {
            let (size, remaining) = extra64.split_at_checked(8).context(BAD)?;
            extended.extend_from_slice(size);
            extra64 = remaining;
        }
    }
    let mut local = dword(&header, 42) as u64;
    if local == u32::MAX as u64 {
        let (offset, remaining) = extra64.split_at_checked(8).context(BAD)?;
        local = qword(offset, 0);
        extra64 = remaining;
    }
    let mut disk = word(&header, 34) as u32;
    if disk == u16::MAX as u32 {
        disk = dword(extra64.get(..4).context(BAD)?, 0);
    }
    let address = absolute(starts, disk, local)?;
    ensure!(address < directory_at, BAD);
    header[34..36].fill(0);
    header[42..46].copy_from_slice(&u32::try_from(address).unwrap_or(u32::MAX).to_le_bytes());
    if address >= u32::MAX as u64 {
        extended.extend_from_slice(&address.to_le_bytes());
    }
    if !extended.is_empty() {
        preserved.extend_from_slice(&1u16.to_le_bytes());
        preserved.extend_from_slice(&u16::try_from(extended.len())?.to_le_bytes());
        preserved.extend_from_slice(&extended);
    }
    header[30..32].copy_from_slice(&u16::try_from(preserved.len())?.to_le_bytes());
    output.write_all(&header)?;
    output.write_all(&name)?;
    output.write_all(&preserved)?;
    output.write_all(&comment)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::super::tests::job;
    use super::*;

    #[test]
    fn info_zip_split_round_trip_from_first_or_last_volume() -> Result<()> {
        if !Path::new("/usr/bin/zip").is_file() {
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let root = root.path();
        for (name, value) in [("one", 1), ("two", 2)] {
            fs::write(root.join(name), vec![value; 77_500])?;
        }
        let status = std::process::Command::new("/usr/bin/zip")
            .current_dir(root)
            .args(["-q", "-0", "-s", "64k", "bundle.zip", "one", "two"])
            .status()?;
        assert!(status.success());
        for selected in ["bundle.z01", "bundle.zip"] {
            let destination = root.join(format!("from-{selected}"));
            fs::create_dir(&destination)?;
            job().extract(
                &File::for_path(root.join(selected)),
                &File::for_path(&destination),
            )?;
            assert_eq!(fs::read(destination.join("bundle/one"))?, vec![1; 77500]);
            assert_eq!(fs::read(destination.join("bundle/two"))?, vec![2; 77500]);
        }
        fs::remove_file(root.join("bundle.z02"))?;
        assert!(
            job()
                .extract(
                    &File::for_path(root.join("bundle.zip")),
                    &File::for_path(root)
                )
                .is_err()
        );
        assert!(!root.join("bundle").exists());
        Ok(())
    }

    #[test]
    fn zip64_with_directory_on_second_disk_checks_offsets() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer.start_file(
            "document",
            zip::write::SimpleFileOptions::default().large_file(true),
        )?;
        writer.write_all(b"data")?;
        let archive = writer.finish()?.into_inner();
        let offset = archive.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let size = 46
            + [28, 30, 32]
                .iter()
                .map(|&at| usize::from(word(&archive[offset..], at)))
                .sum::<usize>();
        let mut second = archive[offset..offset + size].to_vec();
        let mut end = end_records(1, size as u64, 0, size as u64);
        end[16] = 1; // ZIP64 end record and central directory on disk 1
        end[20] = 1;
        end[60] = 1; // ZIP64 locator
        end[72] = 2;
        end[80] = 1; // classic record
        end[82] = 1;
        second.extend_from_slice(&end);
        fs::write(root.join("set.z01"), &archive[..offset])?;
        let last = root.join("set.zip");
        let extract = || job().extract(&File::for_path(&last), &File::for_path(root));
        // Point the file header outside the first disk.
        second[42..46].copy_from_slice(&(offset as u32).to_le_bytes());
        fs::write(&last, &second)?;
        assert!(extract().is_err());
        assert!(!root.join("set").exists());
        second[42..46].fill(0);
        fs::write(&last, &second)?;
        extract()?;
        assert_eq!(fs::read(root.join("set/document"))?, b"data");
        Ok(())
    }

    #[test]
    fn promoted_local_header_offset_can_exceed_four_gibibytes() -> Result<()> {
        let mut header = [0; 46];
        header[..4].copy_from_slice(b"PK\x01\x02");
        header[34] = 1;
        header[42] = 7;
        let mut out = Vec::new();
        let high = 1_u64 << 32;
        translate(
            &mut header.as_slice(),
            &mut out,
            &[0, high, high + 100],
            high + 50,
        )?;
        assert_eq!(word(&out, 34), 0);
        assert_eq!(dword(&out, 42), u32::MAX);
        assert_eq!(word(&out, 46), 1);
        assert_eq!(qword(&out, 50), high + 7);
        Ok(())
    }
}
