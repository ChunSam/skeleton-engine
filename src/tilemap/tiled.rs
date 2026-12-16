//! Bounded import of finite, orthogonal Tiled JSON integer layers.
use super::{Tilemap, TilemapAtlas};
use glam::Vec2;
use serde_json::Value;

/// Invalid JSON or an unsupported Tiled feature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiledMapError(pub String);
impl std::fmt::Display for TiledMapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TiledMapError {}
/// A validated row-major layer, using engine tile IDs (zero is empty).
#[derive(Debug, Clone)]
pub struct TiledLayer {
    rows: Vec<Vec<u32>>,
    tile_size: u32,
    count: u32,
    columns: u32,
}
impl TiledLayer {
    /// Imports one named layer. External tilesets, flipped cells and compressed data are rejected.
    pub fn from_json(bytes: &[u8], name: &str) -> Result<Self, TiledMapError> {
        let err = || TiledMapError("unsupported or malformed Tiled map".into());
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(err());
        }
        let v: Value = serde_json::from_slice(bytes).map_err(|e| TiledMapError(e.to_string()))?;
        let num = |v: &Value, k: &str| {
            v[k].as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(err)
        };
        if v["orientation"] != "orthogonal" || v["infinite"] != false {
            return Err(err());
        }
        let (w, h, t) = (num(&v, "width")?, num(&v, "height")?, num(&v, "tilewidth")?);
        if w == 0
            || h == 0
            || t == 0
            || num(&v, "tileheight")? != t
            || u64::from(w) * u64::from(h) > 1_048_576
        {
            return Err(err());
        }
        let sets = v["tilesets"].as_array().ok_or_else(err)?;
        if sets.len() != 1 || sets[0].get("source").is_some() {
            return Err(err());
        }
        let set = &sets[0];
        let first = num(set, "firstgid")?;
        let count = num(set, "tilecount")?;
        if first == 0
            || count == 0
            || first.checked_add(count).is_none()
            || num(set, "tilewidth")? != t
            || num(set, "tileheight")? != t
        {
            return Err(err());
        }
        let columns = num(set, "columns")?;
        if columns == 0
            || count % columns != 0
            || num(set, "imagewidth")? != columns.checked_mul(t).ok_or_else(err)?
            || num(set, "imageheight")? != (count / columns).checked_mul(t).ok_or_else(err)?
        {
            return Err(TiledMapError("tileset geometry mismatch".into()));
        }
        for key in ["margin", "spacing"] {
            if set.get(key).is_some_and(|x| x.as_u64() != Some(0)) {
                return Err(err());
            }
        }
        if set.get("tileoffset").is_some() || set.get("tiles").is_some() {
            return Err(err());
        }
        let layers = v["layers"].as_array().ok_or_else(err)?;
        let matches: Vec<_> = layers.iter().filter(|l| l["name"] == name).collect();
        if matches.len() != 1 {
            return Err(err());
        }
        let l = matches[0];
        if l["type"] != "tilelayer" || num(l, "width")? != w || num(l, "height")? != h {
            return Err(err());
        }
        for key in ["x", "y", "offsetx", "offsety"] {
            if l.get(key).is_some_and(|x| x.as_f64() != Some(0.0)) {
                return Err(err());
            }
        }
        for key in ["opacity", "parallaxx", "parallaxy"] {
            if l.get(key).is_some_and(|x| x.as_f64() != Some(1.0)) {
                return Err(TiledMapError("layer appearance unsupported".into()));
            }
        }
        if l.get("tintcolor").is_some() || l.get("visible").is_some_and(|x| x != true) {
            return Err(err());
        }
        for key in ["chunks", "encoding", "compression"] {
            if l.get(key).is_some() {
                return Err(err());
            }
        }
        let data = l["data"].as_array().ok_or_else(err)?;
        if data.len() != w as usize * h as usize {
            return Err(err());
        }
        let mut cells = Vec::with_capacity(data.len());
        for cell in data {
            let n = cell
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(err)?;
            if n == 0 {
                cells.push(0);
            } else {
                if n & 0xf0000000 != 0 || n < first || n - first >= count {
                    return Err(err());
                }
                cells.push(n - first + 1);
            }
        }
        Ok(Self {
            rows: cells.chunks(w as usize).map(<[u32]>::to_vec).collect(),
            tile_size: t,
            count,
            columns,
        })
    }
    /// Validated row-major tile IDs.
    pub fn rows(&self) -> &[Vec<u32>] {
        &self.rows
    }
    /// Constructs an orthographic tilemap after checking atlas capacity and origin.
    pub fn into_tilemap(self, atlas: TilemapAtlas, origin: Vec2) -> Result<Tilemap, TiledMapError> {
        if !origin.is_finite()
            || atlas.columns != self.columns
            || atlas.rows != self.count / self.columns
        {
            return Err(TiledMapError("atlas capacity or origin mismatch".into()));
        }
        Ok(Tilemap::new(
            atlas,
            self.rows,
            self.tile_size as f32,
            origin,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MAP: &[u8] = include_bytes!("fixtures/authored.json");
    #[test]
    fn authored_rows_and_strict_rejections() {
        let l = TiledLayer::from_json(MAP, "board").unwrap();
        assert_eq!(l.rows()[2][6], 2);
        assert_eq!(l.rows()[6][2], 1);
        assert!(l
            .clone()
            .into_tilemap(TilemapAtlas::new("x", 1, 2), Vec2::ZERO)
            .is_err());
        assert!(l
            .into_tilemap(TilemapAtlas::new("x", 2, 1), Vec2::ZERO)
            .is_ok());
        for (key, value) in [
            ("offsetx", serde_json::json!(1)),
            ("opacity", serde_json::json!(0.5)),
            ("encoding", serde_json::json!("base64")),
        ] {
            let mut v: Value = serde_json::from_slice(MAP).unwrap();
            v["layers"][0][key] = value;
            assert!(TiledLayer::from_json(&serde_json::to_vec(&v).unwrap(), "board").is_err());
        }
        let mut v: Value = serde_json::from_slice(MAP).unwrap();
        v["layers"][0]["data"][0] = serde_json::json!(0x80000001u32);
        assert!(TiledLayer::from_json(&serde_json::to_vec(&v).unwrap(), "board").is_err());
    }
}
