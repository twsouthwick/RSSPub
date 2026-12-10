use crate::{Article, Digest, ModelProvider, SummaryConfig};
use anyhow::Result;

#[async_trait::async_trait]
pub(super) trait SummaryHarness: Send + Sync {
    async fn generate(&self, articles: &[Article]) -> Result<Digest>;
}

pub(super) async fn create(config: SummaryConfig) -> Result<Box<dyn SummaryHarness>> {
    match config.provider {
        ModelProvider::Copilot { .. } => {
            Ok(Box::new(super::copilot::CopilotHarness::new(config).await?))
        }
    }
}
