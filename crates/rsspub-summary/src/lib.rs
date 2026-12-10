mod copilot;
mod harness;

use anyhow::{Result, ensure};
use std::collections::{HashMap, HashSet};

/// Plain-text article input for one summary request.
pub struct Article {
    /// Opaque identifier, unique within the input batch and echoed in the digest.
    pub id: String,
    /// Article headline.
    pub title: String,
    /// Publication or feed name.
    pub source: String,
    /// Extracted article text.
    pub text: String,
}

/// Selects the model and harness configuration for a summary generator.
pub struct SummaryConfig {
    /// Optional model override; otherwise the harness chooses its default.
    pub model: Option<String>,
    /// Model service and optional connection settings.
    pub provider: ModelProvider,
}

/// The harness used by a summary generator.
pub enum ModelProvider {
    /// Use the Copilot runtime, optionally routing requests to a BYOK endpoint.
    Copilot {
        /// Optional Copilot SDK BYOK connection settings, such as `type` and `baseUrl`.
        byok: Option<HashMap<String, serde_json::Value>>,
    },
}

/// Topics and summaries returned for the input articles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    /// Topics in the order returned by the model.
    pub topics: Vec<Topic>,
}

/// A topic containing one or more article summaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic {
    /// Short topic label.
    pub title: String,
    /// Articles assigned to this topic.
    pub articles: Vec<ArticleSummary>,
}

/// A summary linked to an input article by ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleSummary {
    /// The corresponding input article's ID.
    pub article_id: String,
    /// Concise summary text.
    pub summary: String,
}

/// Generates validated topic summaries.
///
/// The generator owns its runtime; dropping it releases the runtime resources.
pub struct SummaryGenerator {
    harness: Box<dyn harness::SummaryHarness>,
}

impl SummaryGenerator {
    /// Starts the configured summary runtime.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rsspub_summary::{Article, ModelProvider, SummaryConfig, SummaryGenerator};
    ///
    /// # async fn example() -> anyhow::Result<()> {
    /// let generator = SummaryGenerator::new(SummaryConfig {
    ///     model: None,
    ///     provider: ModelProvider::Copilot { byok: None },
    /// })
    /// .await?;
    /// let articles = [Article {
    ///     id: "chapter-1.xhtml".into(),
    ///     title: "Example".into(),
    ///     source: "Example feed".into(),
    ///     text: "Article text.".into(),
    /// }];
    /// let digest = generator.generate(&articles).await?;
    /// # let _ = digest;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn new(config: SummaryConfig) -> Result<Self> {
        Ok(Self {
            harness: harness::create(config).await?,
        })
    }

    /// Summarizes the articles and verifies that every input ID appears once.
    ///
    /// Returns an empty digest for an empty input.
    pub async fn generate(&self, articles: &[Article]) -> Result<Digest> {
        validate_articles(articles)?;
        if articles.is_empty() {
            return Ok(Digest { topics: Vec::new() });
        }
        let digest = self.harness.generate(articles).await?;
        validate_digest(&digest, articles)?;
        Ok(digest)
    }
}

fn validate_articles(articles: &[Article]) -> Result<()> {
    let mut ids = HashSet::new();
    for article in articles {
        ensure!(
            !article.id.trim().is_empty(),
            "Summary article ID must not be empty"
        );
        ensure!(
            ids.insert(&article.id),
            "Summary article IDs must be unique"
        );
    }
    Ok(())
}

fn validate_digest(digest: &Digest, articles: &[Article]) -> Result<()> {
    ensure!(!digest.topics.is_empty(), "Summary returned no topics");
    let expected: HashSet<_> = articles.iter().map(|article| &article.id).collect();
    let mut seen = HashSet::new();
    for topic in &digest.topics {
        ensure!(
            !topic.title.trim().is_empty() && !topic.articles.is_empty(),
            "Summary returned an empty topic"
        );
        for article in &topic.articles {
            ensure!(
                expected.contains(&article.article_id) && seen.insert(&article.article_id),
                "Summary returned an unknown or duplicate article ID"
            );
            ensure!(
                !article.summary.trim().is_empty(),
                "Summary returned empty article text"
            );
        }
    }
    ensure!(seen.len() == expected.len(), "Summary omitted articles");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn article(id: &str) -> Article {
        Article {
            id: id.into(),
            title: "Title".into(),
            source: "Feed".into(),
            text: "Body".into(),
        }
    }

    #[test]
    fn rejects_missing_duplicate_and_unknown_references_independent_of_order() {
        let input = [article("b"), article("a")];
        let digest = |ids: &[&str]| Digest {
            topics: vec![Topic {
                title: "Topic".into(),
                articles: ids
                    .iter()
                    .map(|id| ArticleSummary {
                        article_id: (*id).into(),
                        summary: "Summary".into(),
                    })
                    .collect(),
            }],
        };
        assert!(validate_digest(&digest(&["a", "b"]), &input).is_ok());
        for ids in [vec!["a"], vec!["a", "a"], vec!["a", "c"]] {
            assert!(validate_digest(&digest(&ids), &input).is_err());
        }
        assert!(validate_articles(&[article("same"), article("same")]).is_err());
        assert!(validate_articles(&[article(" ")]).is_err());
    }
}
