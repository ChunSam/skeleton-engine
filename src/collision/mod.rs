pub mod debug;
pub mod grid;
pub mod query;

pub use debug::{CollisionDebugSystem, DebugConfig};
pub use grid::{Collider, CollisionGridSystem, CollisionLayer, SpatialGrid};
pub(crate) use query::QueryScratch;
// query helpers are provided as methods on SpatialGrid, so no separate re-export needed

mod segment;
pub use segment::{SegmentHit, SegmentScratch};
