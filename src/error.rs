use thiserror::Error;

#[derive(Error, Debug)]
pub enum IntegrationError {
    #[error("No provider found for {:?}", url)]
    NoProvider {
        url: String,
        factory: &'static crate::providers::ProviderFactory,
    },
    #[error("mod.io access token expired or invalid (error 11005)")]
    ModioTokenExpired,
}
