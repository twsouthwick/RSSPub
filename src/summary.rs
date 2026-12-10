use crate::feed::Article;
use anyhow::{Context, Result, bail};
use askama::Template;
use rsspub_summary::{Digest, ModelProvider, SummaryConfig, SummaryGenerator};
use std::collections::HashMap;

fn setting(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value.trim().to_owned()).filter(|v| !v.is_empty())),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Invalid {name}")),
    }
}

fn config_from_settings(
    get: impl Fn(&str) -> Result<Option<String>>,
) -> Result<Option<SummaryConfig>> {
    match get("RSSPUB_SUMMARY_MODE")?.as_deref().unwrap_or("off") {
        "off" => return Ok(None),
        "copilot" => {}
        _ => bail!("RSSPUB_SUMMARY_MODE must be off or copilot"),
    }
    let byok = get("RSSPUB_SUMMARY_BYOK")?
        .map(|value| match serde_json::from_str(&value) {
            Ok(serde_json::Value::Object(settings)) => Ok(settings.into_iter().collect()),
            _ => bail!("RSSPUB_SUMMARY_BYOK must be a JSON object"),
        })
        .transpose()?;
    Ok(Some(SummaryConfig {
        model: get("RSSPUB_SUMMARY_MODEL")?,
        provider: ModelProvider::Copilot { byok },
    }))
}

struct SummaryLink {
    title: String,
    summary: String,
    chapter: String,
    original: Option<String>,
}

struct SummaryTopic {
    title: String,
    articles: Vec<SummaryLink>,
}

#[derive(Template)]
#[template(path = "summary.html")]
struct SummaryTemplate {
    topics: Vec<SummaryTopic>,
}

fn render_digest(digest: Digest, chapters: &HashMap<String, &Article>) -> Result<String> {
    let mut topics = Vec::with_capacity(digest.topics.len());
    for topic in digest.topics {
        let mut articles = Vec::with_capacity(topic.articles.len());
        for item in topic.articles {
            let article = chapters
                .get(&item.article_id)
                .context("Summary referenced an unknown article")?;
            let original = url::Url::parse(&article.link)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .map(|url| url.to_string());
            articles.push(SummaryLink {
                title: article.title.clone(),
                summary: item.summary,
                chapter: item.article_id,
                original,
            });
        }
        topics.push(SummaryTopic {
            title: topic.title,
            articles,
        });
    }
    let content = SummaryTemplate { topics }
        .render()
        .context("Failed to render topic summary")?;
    crate::templates::XhtmlWrapper {
        title: "Topic Summary",
        content: &content,
    }
    .render()
    .context("Failed to render summary XHTML")
}

pub async fn generate(
    articles: &[Article],
    filenames: &HashMap<usize, String>,
) -> Result<Option<String>> {
    let Some(config) = config_from_settings(setting)? else {
        return Ok(None);
    };
    if articles.is_empty() {
        return Ok(None);
    }
    let mut chapters = HashMap::new();
    let input: Vec<_> = articles
        .iter()
        .enumerate()
        .map(|(index, article)| {
            let id = filenames[&index].clone();
            chapters.insert(id.clone(), article);
            rsspub_summary::Article {
                id,
                title: article.title.clone(),
                source: article.article_source.source.clone(),
                text: dom_query::Document::from(article.content.as_str())
                    .text()
                    .to_string(),
            }
        })
        .collect();
    let generator = SummaryGenerator::new(config).await?;
    Ok(Some(render_digest(
        generator.generate(&input).await?,
        &chapters,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::ArticleSource;
    use rsspub_summary::{ArticleSummary, Topic};

    #[test]
    fn summary_configuration_is_opt_in() {
        assert!(config_from_settings(|_| Ok(None)).unwrap().is_none());
        let config = |mode: &str, byok: Option<&str>| {
            config_from_settings(|name| {
                Ok(match name {
                    "RSSPUB_SUMMARY_MODE" => Some(mode.into()),
                    "RSSPUB_SUMMARY_MODEL" => Some("example-model".into()),
                    "RSSPUB_SUMMARY_BYOK" => byok.map(str::to_owned),
                    _ => None,
                })
            })
        };
        assert!(matches!(
            config("copilot", None).unwrap().unwrap().provider,
            ModelProvider::Copilot { byok: None }
        ));
        assert!(matches!(
            config("copilot", Some(r#"{"baseUrl":"https://example.com/v1"}"#)).unwrap().unwrap().provider,
            ModelProvider::Copilot { byok: Some(settings) } if settings["baseUrl"] == "https://example.com/v1"
        ));
        assert!(config("copilot", Some("[]")).is_err());
        assert!(config("invalid", None).is_err());
    }

    #[test]
    fn renders_escaped_text_and_trusted_links() {
        let article = |title: &str, link: &str| Article {
            title: title.into(),
            link: link.into(),
            content: "<p>Body</p>".into(),
            pub_date: chrono::Utc::now(),
            article_source: ArticleSource {
                source: "Feed".into(),
                position: 0,
                category: None,
            },
        };
        let articles = [
            article("<script>Title</script>", "https://example.com/a?x=1&y=2"),
            article("Second", "javascript:alert(1)"),
        ];
        let digest = Digest {
            topics: vec![
                Topic {
                    title: "Science".into(),
                    articles: vec![ArticleSummary {
                        article_id: "chapter_4.xhtml".into(),
                        summary: "<b>Summary</b>".into(),
                    }],
                },
                Topic {
                    title: "Technology".into(),
                    articles: vec![ArticleSummary {
                        article_id: "chapter_1.xhtml".into(),
                        summary: "Other".into(),
                    }],
                },
            ],
        };
        let chapters = HashMap::from([
            ("chapter_1.xhtml".into(), &articles[1]),
            ("chapter_4.xhtml".into(), &articles[0]),
        ]);
        let html = render_digest(digest, &chapters).unwrap();
        let document = dom_query::Document::from(html.as_str());
        assert_eq!(
            document.select("a[href='chapter_4.xhtml']").text().as_ref(),
            "<script>Title</script>"
        );
        assert_eq!(
            document.select("a[href='chapter_1.xhtml']").text().as_ref(),
            "Second"
        );
        assert_eq!(
            document
                .select("a[href='https://example.com/a?x=1&y=2']")
                .text()
                .as_ref(),
            "Original article online"
        );
        assert!(document.text().contains("<b>Summary</b>"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<b>"));
        assert!(!html.contains("javascript:"));
        assert_eq!(html.matches("<h2>").count(), 2);
    }
}
