//! LRU-bounded picture-tile cache for static Group subtrees (TileCacheHint::Auto/Cache) keyed by
//! (NodeId, content_fingerprint, scale_percent), with immediate invalidation on fingerprint change.
//! Serves tiles only at their rasterized origin and clipped size (TileCache::get_placed).

use std::collections::HashMap;

use seeddesk_scene::NodeId;
use serde::{Deserialize, Serialize};

use crate::color::{f64_to_rgba8, linear_premul_to_encoded_straight, ColorSpaceMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TileKey {
    pub node_id: NodeId,
    pub content_fingerprint: u64,
    pub scale_percent: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TilePixels {
    Rgba8 {
        pixels: Vec<u8>,
        premultiplied: bool,
    },
    /// High-precision straight encoded sRGB RGBA floats (`width * height` pixels),
    /// preserving 0-LSB accuracy for translucent/antialiased cached subtrees.
    EncodedStraightF32(Vec<[f32; 4]>),
    /// High-precision premultiplied linear RGBA floats (`width * height` pixels)
    /// for [`ColorSpaceMode::LinearFp16`] composition.
    LinearPremulF32(Vec<[f32; 4]>),
}

impl TilePixels {
    pub fn byte_size(&self) -> usize {
        match self {
            Self::Rgba8 { pixels, .. } => pixels.len(),
            Self::EncodedStraightF32(v) | Self::LinearPremulF32(v) => {
                v.len() * std::mem::size_of::<[f32; 4]>()
            }
        }
    }

    /// Converts this tile into encoded 8-bit straight RGBA bytes.
    pub fn to_rgba8(&self) -> Vec<u8> {
        match self {
            Self::Rgba8 {
                pixels,
                premultiplied: false,
            } => pixels.clone(),
            Self::Rgba8 {
                pixels,
                premultiplied: true,
            } => {
                let mut out = Vec::with_capacity(pixels.len());
                for chunk in pixels.as_chunks::<4>().0 {
                    let a = chunk[3];
                    if a == 0 {
                        out.extend_from_slice(&[0u8; 4]);
                    } else if a == 255 {
                        out.extend_from_slice(chunk);
                    } else {
                        let af = f64::from(a) / 255.0;
                        out.push(
                            ((f64::from(chunk[0]) / 255.0 / af).clamp(0.0, 1.0) * 255.0).round()
                                as u8,
                        );
                        out.push(
                            ((f64::from(chunk[1]) / 255.0 / af).clamp(0.0, 1.0) * 255.0).round()
                                as u8,
                        );
                        out.push(
                            ((f64::from(chunk[2]) / 255.0 / af).clamp(0.0, 1.0) * 255.0).round()
                                as u8,
                        );
                        out.push(a);
                    }
                }
                out
            }
            Self::EncodedStraightF32(pixels) => {
                let mut out = Vec::with_capacity(pixels.len() * 4);
                for &p in pixels {
                    out.extend_from_slice(&f64_to_rgba8(p.map(f64::from)));
                }
                out
            }
            Self::LinearPremulF32(pixels) => {
                let mut out = Vec::with_capacity(pixels.len() * 4);
                for &p in pixels {
                    let encoded = linear_premul_to_encoded_straight(p.map(f64::from));
                    out.extend_from_slice(&f64_to_rgba8(encoded));
                }
                out
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CachedTile {
    pub origin: [i32; 2],
    pub width: u32,
    pub height: u32,
    pub color_mode: ColorSpaceMode,
    pub pixels: TilePixels,
}

impl CachedTile {
    pub fn byte_size(&self) -> usize {
        self.pixels.byte_size()
    }
}

/// Content-free cache telemetry counters for [`TileCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub entry_count: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    tile: CachedTile,
    last_used_seq: u64,
}

#[derive(Clone, Debug)]
pub struct TileCache {
    max_bytes: usize,
    used_bytes: usize,
    seq: u64,
    entries: HashMap<TileKey, CacheEntry>,
    /// Tracks the active fingerprint per `(NodeId, scale_percent)` so a changed
    /// fingerprint immediately evicts stale cached pixels for that node.
    active_by_node: HashMap<(NodeId, u16), u64>,
    hits: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
}

impl Default for TileCache {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_BYTES)
    }
}

impl TileCache {
    pub const DEFAULT_MAX_BYTES: usize = 32 * 1024 * 1024;

    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            seq: 0,
            entries: HashMap::new(),
            active_by_node: HashMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            invalidations: 0,
        }
    }

    /// Looks up a cached tile for key and color_mode; on miss, immediately invalidates any stale
    /// entry with an older fingerprint for (key.node_id, key.scale_percent).
    pub fn get(&mut self, key: TileKey, color_mode: ColorSpaceMode) -> Option<&CachedTile> {
        self.lookup(key, color_mode, None)
    }

    /// Like get, requiring an exact width x height at origin; tiles rasterized elsewhere or clipped
    /// to a smaller surface (another output or pre-growth viewport) are invalidated instead of
    /// composited truncated.
    pub fn get_placed(
        &mut self,
        key: TileKey,
        color_mode: ColorSpaceMode,
        origin: [i32; 2],
        size: [u32; 2],
    ) -> Option<&CachedTile> {
        self.lookup(key, color_mode, Some((origin, size)))
    }

    fn lookup(
        &mut self,
        key: TileKey,
        color_mode: ColorSpaceMode,
        placement: Option<([i32; 2], [u32; 2])>,
    ) -> Option<&CachedTile> {
        let node_slot = (key.node_id, key.scale_percent);
        if let Some(&prev_fp) = self.active_by_node.get(&node_slot) {
            if prev_fp != key.content_fingerprint {
                self.remove_exact(TileKey {
                    content_fingerprint: prev_fp,
                    ..key
                });
                self.active_by_node.remove(&node_slot);
                self.invalidations = self.invalidations.saturating_add(1);
            }
        }

        let matches_mode = self.entries.get(&key).is_some_and(|e| {
            e.tile.color_mode == color_mode
                && placement.is_none_or(|(origin, [width, height])| {
                    e.tile.origin == origin && e.tile.width == width && e.tile.height == height
                })
        });

        if matches_mode {
            self.seq = self.seq.saturating_add(1);
            self.hits = self.hits.saturating_add(1);
            let seq = self.seq;
            let entry = self.entries.get_mut(&key).expect("checked above");
            entry.last_used_seq = seq;
            Some(&entry.tile)
        } else {
            // A tile of another colour mode or placement for the same key
            // is stale: invalidate it immediately.
            if self.entries.contains_key(&key) {
                self.remove_exact(key);
                self.active_by_node.remove(&node_slot);
                self.invalidations = self.invalidations.saturating_add(1);
            }
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Inserts tile under key, immediately invalidating any prior fingerprint for (key.node_id,
    /// key.scale_percent) and LRU-evicting to max_bytes; returns false if the single tile exceeds
    /// max_bytes.
    pub fn insert(&mut self, key: TileKey, tile: CachedTile) -> bool {
        let node_slot = (key.node_id, key.scale_percent);
        if let Some(&prev_fp) = self.active_by_node.get(&node_slot) {
            if prev_fp != key.content_fingerprint {
                self.remove_exact(TileKey {
                    content_fingerprint: prev_fp,
                    ..key
                });
                self.invalidations = self.invalidations.saturating_add(1);
            }
        }
        if self.entries.contains_key(&key) {
            self.remove_exact(key);
        }

        let needed = tile.byte_size();
        if needed > self.max_bytes {
            self.active_by_node.remove(&node_slot);
            return false;
        }

        while self.used_bytes.saturating_add(needed) > self.max_bytes {
            if !self.evict_lru() {
                return false;
            }
        }

        self.seq = self.seq.saturating_add(1);
        self.used_bytes += needed;
        self.entries.insert(
            key,
            CacheEntry {
                tile,
                last_used_seq: self.seq,
            },
        );
        self.active_by_node
            .insert(node_slot, key.content_fingerprint);
        true
    }

    /// Convenience helper to insert an RGBA8 straight-alpha tile.
    pub fn insert_rgba8(
        &mut self,
        key: TileKey,
        origin: [i32; 2],
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    ) -> bool {
        self.insert(
            key,
            CachedTile {
                origin,
                width,
                height,
                color_mode: ColorSpaceMode::EncodedSrgb,
                pixels: TilePixels::Rgba8 {
                    pixels,
                    premultiplied: false,
                },
            },
        )
    }

    pub fn invalidate_node(&mut self, node_id: NodeId) {
        let to_remove: Vec<TileKey> = self
            .entries
            .keys()
            .copied()
            .filter(|k| k.node_id == node_id)
            .collect();
        for key in to_remove {
            self.remove_exact(key);
            self.active_by_node
                .remove(&(key.node_id, key.scale_percent));
            self.invalidations = self.invalidations.saturating_add(1);
        }
    }

    /// Clears all cached tiles while preserving cumulative telemetry counters.
    pub fn clear(&mut self) {
        let removed = self.entries.len() as u64;
        self.entries.clear();
        self.active_by_node.clear();
        self.used_bytes = 0;
        self.invalidations = self.invalidations.saturating_add(removed);
    }

    pub fn stats(&self) -> TileCacheStats {
        TileCacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            invalidations: self.invalidations,
            entry_count: self.entries.len(),
            used_bytes: self.used_bytes,
            max_bytes: self.max_bytes,
        }
    }

    pub fn contains(&self, key: TileKey) -> bool {
        self.entries.contains_key(&key)
    }

    fn remove_exact(&mut self, key: TileKey) {
        if let Some(removed) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(removed.tile.byte_size());
        }
    }

    fn evict_lru(&mut self) -> bool {
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(&key, _)| key);
        let Some(victim_key) = victim else {
            return false;
        };
        self.remove_exact(victim_key);
        let slot = (victim_key.node_id, victim_key.scale_percent);
        if self.active_by_node.get(&slot) == Some(&victim_key.content_fingerprint) {
            self.active_by_node.remove(&slot);
        }
        self.evictions = self.evictions.saturating_add(1);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_cache_hits_invalidates_on_fingerprint_change_and_evicts_lru() {
        let mut cache = TileCache::new(64);
        let k1 = TileKey {
            node_id: NodeId(1),
            content_fingerprint: 100,
            scale_percent: 100,
        };
        let k2 = TileKey {
            node_id: NodeId(2),
            content_fingerprint: 200,
            scale_percent: 100,
        };

        assert!(cache.get(k1, ColorSpaceMode::EncodedSrgb).is_none());
        assert_eq!(cache.stats().misses, 1);

        assert!(cache.insert_rgba8(k1, [0, 0], 4, 2, vec![1u8; 32]));
        assert!(cache.insert_rgba8(k2, [0, 0], 4, 2, vec![2u8; 32]));
        assert_eq!(cache.stats().used_bytes, 64);

        assert!(cache.get(k1, ColorSpaceMode::EncodedSrgb).is_some());
        assert_eq!(cache.stats().hits, 1);

        let k3 = TileKey {
            node_id: NodeId(3),
            content_fingerprint: 300,
            scale_percent: 100,
        };
        assert!(cache.insert_rgba8(k3, [0, 0], 4, 2, vec![3u8; 32]));
        assert!(!cache.contains(k2));
        assert!(cache.contains(k1));
        assert_eq!(cache.stats().evictions, 1);

        let k1_mutated = TileKey {
            node_id: NodeId(1),
            content_fingerprint: 101,
            scale_percent: 100,
        };
        assert!(cache.get(k1_mutated, ColorSpaceMode::EncodedSrgb).is_none());
        assert!(!cache.contains(k1));
        assert_eq!(cache.stats().invalidations, 1);
    }
}
