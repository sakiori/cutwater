//! The adapter of units that belong to no ecosystem: their files hold no
//! version, so the version manifest alone does, and nothing publishes them.

use super::{
    AcceptsRequest, Adapter, AdapterError, Adoption, DiscoverRequest, Discovery, InspectRequest,
    Inspection, Location, LockfileRequest, Lockfiles, PrepareRequest, Prepared, Publications,
    PublishRequest, Published, PublishedRequest, Tools, ToolsRequest, UnitVersion, WriteRequest,
    Writes,
};
use crate::manifest::MANIFEST_FILE;

pub struct NoAdapter;

impl Adapter for NoAdapter {
    /// Nothing in a repository marks such a unit, so each is listed by
    /// hand.
    fn discover(&self, _request: &DiscoverRequest) -> Result<Discovery, AdapterError> {
        Ok(Discovery::default())
    }

    /// A unit declares the version the manifest holds for it, and none
    /// before the manifest has its entry. It refers to no unit, and no
    /// unit's files can refer to it.
    fn inspect(&self, request: &InspectRequest) -> Result<Inspection, AdapterError> {
        let units = request
            .units
            .iter()
            .filter_map(|unit| {
                let released = request
                    .released
                    .iter()
                    .find(|released| released.unit == unit.name)?;
                Some(UnitVersion {
                    name: unit.name.clone(),
                    package: unit.name.clone(),
                    version: released.version.clone(),
                    holds_release: true,
                    location: Location {
                        file: MANIFEST_FILE.to_string(),
                        keys: vec!["units".to_string(), unit.name.clone()],
                    },
                })
            })
            .collect();
        Ok(Inspection {
            units,
            edges: Vec::new(),
            problems: Vec::new(),
            no_registry: request.units.iter().map(|unit| unit.name.clone()).collect(),
        })
    }

    fn accepts(&self, request: &AcceptsRequest) -> Result<bool, AdapterError> {
        Err(AdapterError::new(
            &request.file,
            format!(
                "`{}` is a range of a unit without an adapter, which nothing can refer to",
                request.range
            ),
        ))
    }

    /// The manifest is the only file that holds the version, and `version`
    /// writes it itself.
    fn write(&self, _request: &WriteRequest) -> Result<Writes, AdapterError> {
        Ok(Writes::default())
    }

    fn lockfiles(&self, _request: &LockfileRequest) -> Result<Lockfiles, AdapterError> {
        Ok(Lockfiles::default())
    }

    fn adopt(&self, _request: &InspectRequest) -> Result<Adoption, AdapterError> {
        Ok(Adoption::default())
    }

    fn published(&self, _request: &PublishedRequest) -> Result<Publications, AdapterError> {
        Err(no_registry())
    }

    fn prepare(&self, _request: &PrepareRequest) -> Result<Prepared, AdapterError> {
        Ok(Prepared::default())
    }

    fn publishing_tools(&self, _request: &ToolsRequest) -> Result<Tools, AdapterError> {
        Ok(Tools::default())
    }

    fn publish(&self, _request: &PublishRequest) -> Result<Published, AdapterError> {
        Err(no_registry())
    }
}

/// The error of a question or a publication that the core never sends: it
/// asks no registry about a unit that `inspect` names as having none.
fn no_registry() -> AdapterError {
    AdapterError::new(
        MANIFEST_FILE,
        "a unit without an adapter has no registry to ask or to publish to",
    )
}
