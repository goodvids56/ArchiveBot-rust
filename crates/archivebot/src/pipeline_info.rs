//! Looks up the pipeline a job runs on.

use std::collections::HashMap;

use redis::aio::ConnectionManager;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineInfo {
    pub id: String,
    /// The pipeline's nickname, or `(anonymous)` if it never sent one.
    pub nickname: String,
}

impl PipelineInfo {
    /// Returns `None` if the job has no pipeline.
    pub async fn from_pipeline_id(
        redis: &ConnectionManager,
        pipeline_id: Option<&str>,
    ) -> redis::RedisResult<Option<Self>> {
        let Some(id) = pipeline_id else {
            return Ok(None);
        };
        let mut con = redis.clone();
        let h: HashMap<String, String> =
            redis::cmd("HGETALL").arg(id).query_async(&mut con).await?;
        Ok(Some(PipelineInfo {
            id: id.to_string(),
            nickname: h
                .get("nickname")
                .cloned()
                .unwrap_or_else(|| "(anonymous)".to_string()),
        }))
    }
}
