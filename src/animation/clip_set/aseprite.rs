//! Strict Aseprite array JSON importer. Rendering remains UV-only.
use super::*;
use serde_json::Value;
/// Invalid or unsupported Aseprite export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsepriteError(pub String);
impl std::fmt::Display for AsepriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for AsepriteError {}
impl AnimationClipSet {
    /// Reads forward tags with uniform durations and untrimmed, unrotated frames.
    pub fn from_aseprite_json(bytes: &[u8], image_px: [u32; 2]) -> Result<Self, AsepriteError> {
        let err = || AsepriteError("unsupported or malformed Aseprite export".into());
        if bytes.len() > 8 * 1024 * 1024 || image_px.contains(&0) {
            return Err(err());
        }
        let v: Value = serde_json::from_slice(bytes).map_err(|e| AsepriteError(e.to_string()))?;
        let num = |v: &Value, k: &str| {
            v[k].as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(err)
        };
        let size = &v["meta"]["size"];
        if [num(size, "w")?, num(size, "h")?] != image_px {
            return Err(err());
        }
        let frames = v["frames"].as_array().ok_or_else(err)?;
        let tags = v["meta"]["frameTags"].as_array().ok_or_else(err)?;
        if frames.is_empty() || tags.is_empty() {
            return Err(err());
        }
        let mut parsed = Vec::new();
        for f in frames {
            if f["rotated"] != false || f["trimmed"] != false {
                return Err(err());
            }
            let r = &f["frame"];
            let (x, y, w, h) = (num(r, "x")?, num(r, "y")?, num(r, "w")?, num(r, "h")?);
            if w == 0
                || h == 0
                || x.checked_add(w).is_none_or(|a| a > image_px[0])
                || y.checked_add(h).is_none_or(|a| a > image_px[1])
            {
                return Err(err());
            }
            let source = &f["sourceSize"];
            let sprite = &f["spriteSourceSize"];
            if num(source, "w")? != w
                || num(source, "h")? != h
                || num(sprite, "x")? != 0
                || num(sprite, "y")? != 0
                || num(sprite, "w")? != w
                || num(sprite, "h")? != h
            {
                return Err(AsepriteError(
                    "trim offsets or source dimensions unsupported".into(),
                ));
            }
            let d = num(f, "duration")?;
            if d == 0 {
                return Err(err());
            }
            parsed.push((
                UvRect::new(
                    x as f32 / image_px[0] as f32,
                    y as f32 / image_px[1] as f32,
                    w as f32 / image_px[0] as f32,
                    h as f32 / image_px[1] as f32,
                ),
                d,
            ));
        }
        // Bound expanded output before scanning or cloning any tag ranges: compact JSON can
        // otherwise amplify into tags × frames allocations.
        let mut total = 0usize;
        for tag in tags {
            let a = num(tag, "from")? as usize;
            let b = num(tag, "to")? as usize;
            if a > b || b >= parsed.len() {
                return Err(err());
            }
            total = total.checked_add(b - a + 1).ok_or_else(err)?;
            if total > 65_536 {
                return Err(AsepriteError("expanded tag frames exceed 65536".into()));
            }
        }
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for tag in tags {
            let name = tag["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .ok_or_else(err)?;
            if !seen.insert(name) || tag["direction"] != "forward" {
                return Err(err());
            }
            let (a, b) = (num(tag, "from")? as usize, num(tag, "to")? as usize);
            if a > b || b >= parsed.len() {
                return Err(err());
            }
            let d = parsed[a].1;
            if parsed[a..=b].iter().any(|p| p.1 != d) {
                return Err(err());
            }
            entries.push((
                name.to_owned(),
                AnimationClip {
                    frames: parsed[a..=b].iter().map(|p| p.0).collect(),
                    fps: 1000.0 / d as f32,
                    looping: true,
                },
            ));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let names = entries
            .iter()
            .enumerate()
            .map(|(i, (n, _))| (n.clone(), i))
            .collect();
        Ok(Self {
            names,
            clips: entries.into_iter().map(|(_, c)| c).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CLIPS: &[u8] = include_bytes!("fixtures/player.json");
    #[test]
    fn imports_real_aseprite_1_2_8_export() {
        let clips = AnimationClipSet::from_aseprite_json(
            include_bytes!("fixtures/peachy-spinner.json"),
            [1152, 128],
        )
        .unwrap();
        let clip = &clips.clips()[clips.index("Spin").unwrap()];
        assert_eq!(clip.frames.len(), 9);
        assert_eq!(clip.fps, 10.0);
        assert_eq!(
            clip.frames[8],
            UvRect::new(1024.0 / 1152.0, 0.0, 128.0 / 1152.0, 1.0)
        );
    }
    #[test]
    fn rejects_tag_expansion_before_cloning() {
        let mut v: Value = serde_json::from_slice(CLIPS).unwrap();
        let tag = v["meta"]["frameTags"][0].clone();
        v["meta"]["frameTags"] = serde_json::Value::Array(
            (0..20_000)
                .map(|i| {
                    let mut t = tag.clone();
                    t["name"] = serde_json::json!(format!("tag{i}"));
                    t
                })
                .collect(),
        );
        let e = AnimationClipSet::from_aseprite_json(&serde_json::to_vec(&v).unwrap(), [256, 256])
            .unwrap_err();
        assert!(e.0.contains("65536"));
    }
    #[test]
    fn names_bounds_timing_and_trim() {
        let set = AnimationClipSet::from_aseprite_json(CLIPS, [256, 256]).unwrap();
        assert_eq!(set.index("fall"), Some(0));
        assert_eq!(set.clips()[set.index("idle").unwrap()].fps, 4.0);
        for (key, value) in [
            ("duration", serde_json::json!(0)),
            ("trimmed", serde_json::json!(true)),
        ] {
            let mut v: Value = serde_json::from_slice(CLIPS).unwrap();
            v["frames"][0][key] = value;
            assert!(AnimationClipSet::from_aseprite_json(
                &serde_json::to_vec(&v).unwrap(),
                [256, 256]
            )
            .is_err());
        }
        let mut v: Value = serde_json::from_slice(CLIPS).unwrap();
        v["frames"][0]["frame"]["x"] = serde_json::json!(3);
        let set =
            AnimationClipSet::from_aseprite_json(&serde_json::to_vec(&v).unwrap(), [256, 256])
                .unwrap();
        assert_eq!(
            set.clips()[set.index("idle").unwrap()].frames[0].u_offset,
            3.0 / 256.0
        );
        v["frames"][0]["spriteSourceSize"]["x"] = serde_json::json!(1);
        assert!(
            AnimationClipSet::from_aseprite_json(&serde_json::to_vec(&v).unwrap(), [256, 256])
                .is_err()
        );
    }
}
