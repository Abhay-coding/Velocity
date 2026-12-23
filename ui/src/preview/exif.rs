//! Reads the few camera facts worth showing. Location data is never read.
struct Tiff<'a> {
    bytes: &'a [u8],
    little: bool,
}

impl<'a> Tiff<'a> {
    fn u16(&self, at: usize) -> Option<u16> {
        let bytes = self.bytes.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let bytes = self.bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) })
    }

    fn entries(&self, at: usize) -> impl Iterator<Item = (u16, u16, usize, usize)> + '_ {
        let count = self.u16(at).unwrap_or(0).min(200) as usize;
        (0..count).filter_map(move |index| {
            let entry = at + 2 + index * 12;
            let (kind, count) = (self.u16(entry + 2)?, self.u32(entry + 4)? as usize);
            let size = match kind { 2 => 1, 3 => 2, 5 | 10 => 8, _ => 4 };
            let place = if count.checked_mul(size)? <= 4 { entry + 8 } else { self.u32(entry + 8)? as usize };
            Some((self.u16(entry)?, kind, count, place))
        })
    }

    fn text(&self, at: usize, count: usize) -> Option<String> {
        let bytes = self.bytes.get(at..at.checked_add(count.min(120))?)?;
        let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
        let text: String = String::from_utf8_lossy(&bytes[..end]).trim().chars().filter(|ch| !ch.is_control()).collect();
        (!text.is_empty()).then_some(text)
    }

    fn ratio(&self, at: usize) -> Option<(u32, u32)> {
        let value = (self.u32(at)?, self.u32(at.checked_add(4)?)?);
        (value.1 != 0).then_some(value)
    }
}

pub(super) fn facts(bytes: &[u8]) -> Vec<(String, String)> {
    read(bytes).unwrap_or_default()
}

fn read(bytes: &[u8]) -> Option<Vec<(String, String)>> {
    let bytes = bytes.strip_prefix(b"Exif\0\0").unwrap_or(bytes);
    let tiff = Tiff { bytes, little: match bytes.get(..2)? { b"II" => true, b"MM" => false, _ => return None } };
    let (mut make, mut model, mut taken, mut lens) = (None, None, None, None);
    let (mut exposure, mut aperture, mut iso, mut focal) = (None, None, None, None);
    let mut nested = None;
    for (tag, kind, count, at) in tiff.entries(tiff.u32(4)? as usize) {
        match (tag, kind) {
            (0x010f, 2) => make = tiff.text(at, count),
            (0x0110, 2) => model = tiff.text(at, count),
            (0x8769, _) => nested = tiff.u32(at),
            _ => {}
        }
    }
    if let Some(at) = nested {
        for (tag, kind, count, at) in tiff.entries(at as usize) {
            match (tag, kind) {
                (0x829a, 5) => exposure = tiff.ratio(at),
                (0x829d, 5) => aperture = tiff.ratio(at),
                (0x8827, 3) => iso = tiff.u16(at),
                (0x9003, 2) => taken = tiff.text(at, count),
                (0x920a, 5) => focal = tiff.ratio(at),
                (0xa434, 2) => lens = tiff.text(at, count),
                _ => {}
            }
        }
    }
    let mut facts = Vec::new();
    let mut add = |name: &str, value: Option<String>| facts.extend(value.map(|value| (name.to_owned(), value)));
    add("Camera", match (make, model) {
        (Some(make), Some(model)) if !model.starts_with(&make) => Some(format!("{make} {model}")),
        (make, model) => model.or(make),
    });
    add("Lens", lens);
    let shot: Vec<String> = [
        exposure.filter(|value| value.0 > 0).map(|(top, bottom)| if top >= bottom { format!("{:.1} s", f64::from(top) / f64::from(bottom)) } else { format!("1/{} s", (f64::from(bottom) / f64::from(top)).round()) }),
        aperture.map(|(top, bottom)| format!("f/{:.1}", f64::from(top) / f64::from(bottom))),
        iso.map(|iso| format!("ISO {iso}")),
        focal.map(|(top, bottom)| format!("{:.0} mm", f64::from(top) / f64::from(bottom))),
    ].into_iter().flatten().collect();
    add("Exposure", (!shot.is_empty()).then(|| shot.join("  ·  ")));
    add("Taken", taken.map(|taken| taken.replacen(':', "-", 2)));
    Some(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_facts_are_read_and_damaged_data_is_ignored() {
        let mut bytes = b"II*\0\x08\0\0\0\x02\0".to_vec();
        for (tag, kind, count, value) in [(0x0110u16, 2u16, 4u32, *b"X10\0"), (0x8769, 4, 1, 38u32.to_le_bytes())] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(kind.to_le_bytes());
            bytes.extend(count.to_le_bytes());
            bytes.extend(value);
        }
        bytes.extend([0; 4]);
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(0x829au16.to_le_bytes());
        bytes.extend(5u16.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(56u32.to_le_bytes());
        bytes.resize(56, 0);
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(250u32.to_le_bytes());
        assert_eq!(facts(&bytes), [("Camera".to_owned(), "X10".to_owned()), ("Exposure".into(), "1/250 s".into())]);
        for end in 0..bytes.len() {
            facts(&bytes[..end]);
        }
        for at in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] = 0xff;
            facts(&damaged);
        }
    }
}
