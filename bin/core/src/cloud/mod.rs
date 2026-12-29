pub mod aws;

#[derive(Debug)]
pub enum BuildCleanupData {
  /// Store the builder id if it needs
  /// to be removed from builder_usage_cache.
  Server(Option<String>),
  /// Give back the shared connection to the Url Builder with this
  /// id (see [crate::helpers::builder::UrlBuilderConnections]).
  Url(String),
  /// Clean up AWS instance
  Aws { instance_id: String, region: String },
}
