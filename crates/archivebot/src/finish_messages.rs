//! Messages announcing finished and aborted jobs.
//!
//! When a job ends, the pipeline pushes the job's info document onto the
//! `finish_notifications` list.  The bot periodically drains the list and
//! turns the documents into per-channel messages.

use indexmap::IndexMap;
use serde_json::Value;

use crate::ruby::{truthy, value_to_s};

/// Groups finish documents by channel (`started_in`) and generates one
/// message per job.  Channels appear in the order first seen.
pub fn generate_messages(infos: &[Value]) -> IndexMap<Option<String>, Vec<String>> {
    let mut by_channel: IndexMap<Option<String>, IndexMap<String, Vec<&Value>>> = IndexMap::new();
    for info in infos {
        let channel = info
            .get("started_in")
            .and_then(Value::as_str)
            .map(str::to_string);
        let user = value_to_s(info.get("started_by"));
        by_channel
            .entry(channel)
            .or_default()
            .entry(user)
            .or_default()
            .push(info);
    }

    by_channel
        .into_iter()
        .map(|(channel, by_user)| {
            let mut list = Vec::new();
            for (user, infos) in by_user {
                for info in infos {
                    let url = value_to_s(info.get("url"));
                    if truthy(info.get("aborted")) {
                        list.push(format!("{user}: Your job for {url} was aborted."));
                    } else {
                        list.push(format!("{user}: Your job for {url} has finished."));
                    }
                }
            }
            (channel, list)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msgs(infos: Value) -> IndexMap<Option<String>, Vec<String>> {
        generate_messages(infos.as_array().unwrap())
    }

    fn ch(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    #[test]
    fn one_job_for_one_person() {
        let m = msgs(
            json!([{"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.org"}]),
        );
        assert_eq!(
            m[&ch("#quux")],
            vec!["foobar: Your job for http://www.example.org has finished."]
        );
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn aborted_job() {
        let m = msgs(
            json!([{"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.org", "aborted": true}]),
        );
        assert_eq!(
            m[&ch("#quux")],
            vec!["foobar: Your job for http://www.example.org was aborted."]
        );
    }

    #[test]
    fn one_job_per_person_for_two_people() {
        let m = msgs(json!([
            {"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.org", "finished_at": 1234567890},
            {"started_by": "quxbaz", "started_in": "#grault", "url": "http://www.example.net", "finished_at": 1234567890}
        ]));
        assert_eq!(
            m[&ch("#quux")],
            vec!["foobar: Your job for http://www.example.org has finished."]
        );
        assert_eq!(
            m[&ch("#grault")],
            vec!["quxbaz: Your job for http://www.example.net has finished."]
        );
    }

    #[test]
    fn mixed_aborts_and_completes_for_one_person() {
        let m = msgs(json!([
            {"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.org"},
            {"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.com", "aborted": true},
            {"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.net"},
            {"started_by": "foobar", "started_in": "#quux", "url": "http://www.example.biz", "aborted": true}
        ]));
        let mut got = m[&ch("#quux")].clone();
        got.sort();
        assert_eq!(
            got,
            vec![
                "foobar: Your job for http://www.example.biz was aborted.",
                "foobar: Your job for http://www.example.com was aborted.",
                "foobar: Your job for http://www.example.net has finished.",
                "foobar: Your job for http://www.example.org has finished.",
            ]
        );
    }
}
