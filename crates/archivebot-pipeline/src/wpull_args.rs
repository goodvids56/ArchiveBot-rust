//! Builds wpull's command line for an item.

use crate::item::{ItemData, set};

/// Name of the hooks script, relative to the pipeline directory (wpull runs
/// there).
pub const HOOKS_SCRIPT: &str = "wpull_hooks.py";

#[derive(Debug, Clone)]
pub struct WpullArgs {
    pub default_user_agent: String,
    pub wpull_exe: String,
    pub phantomjs_exe: String,
    pub finished_warcs_dir: String,
    /// The wpull plugin script (dupe spotting).
    pub plugin_script: String,
}

impl WpullArgs {
    /// Returns the arguments, and messages to log about them.
    pub fn realize(&self, item: &ItemData) -> (Vec<String>, Vec<String>) {
        let mut log = Vec::new();
        let user_agent = item
            .user_agent
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.default_user_agent.clone());
        let s = |v: &str| v.to_string();

        let mut args: Vec<String> = vec![
            s(&self.wpull_exe),
            s("-U"),
            user_agent,
            s("--header"),
            s("Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            s("--quiet"),
            s("-o"),
            format!("{}/wpull.log", item.item_dir),
            s("--database"),
            format!("{}/wpull.db", item.item_dir),
            s("--html-parser"),
            s("libxml2-lxml"),
            s("--plugin-script"),
            s(&self.plugin_script),
            s("--plugin-args"),
            format!(" --dupes-db {}/dupes_db", item.item_dir),
            s("--save-cookies"),
            s(&item.cookie_jar),
            s("--no-check-certificate"),
            s("--delete-after"),
            s("--no-robots"),
            s("--page-requisites"),
            s("--no-parent"),
            s("--sitemaps"),
            s("--inet4-only"),
            s("--timeout"),
            s("20"),
            s("--tries"),
            s("3"),
            s("--waitretry"),
            s("5"),
            s("--warc-file"),
            format!("{}/{}", item.item_dir, item.warc_file_base),
            s("--warc-max-size"),
            s("5368709120"),
            s("--warc-header"),
            s("operator: Archive Team"),
            s("--warc-header"),
            s("downloaded-by: ArchiveBot"),
            s("--warc-header"),
            format!(
                "archivebot-job-ident: {}",
                item.ident.as_deref().unwrap_or("")
            ),
            s("--warc-move"),
            s(&self.finished_warcs_dir),
            s("--python-script"),
            s(HOOKS_SCRIPT),
            s("--phantomjs-exe"),
            s(&self.phantomjs_exe),
            s("--debug-manhole"),
            s("--strip-session-id"),
            s("--escaped-fragment"),
            s("--session-timeout"),
            s("21600"),
            s("--monitor-disk"),
            s("50m"),
            s("--monitor-memory"),
            s("10k"),
        ];

        if item.url.starts_with("http://www.reddit.com/")
            || item.url.starts_with("https://www.reddit.com/")
        {
            args.extend([s("--header"), s("Cookie: over18=1")]);
        }

        // !ao < FILE
        match &item.source_url_file {
            Some(f) if !f.is_empty() => args.extend([s("-i"), f.clone()]),
            _ => {
                if !item.url.is_empty() {
                    args.push(item.url.clone());
                }
            }
        }

        // Recursive fetch / host-spanning
        if item.recursive {
            args.push(s("--recursive"));
            if let Some(depth) = item.depth.as_deref().filter(|d| !d.is_empty()) {
                args.extend([s("--level"), s(depth)]);
            }
        }
        args.push(s("--span-hosts-allow"));
        if item.recursive && !set(&item.no_offsite_links) {
            args.push(s("page-requisites,linked-pages"));
        } else {
            args.push(s("page-requisites"));
        }

        // PhantomJS
        if item.grabber.as_deref() == Some("phantomjs") {
            log.push(s("Telling wpull to use PhantomJS."));
            let mut phantomjs_args = vec![
                s("--phantomjs"),
                s("--phantomjs-scroll"),
                item.phantomjs_scroll.clone().unwrap_or_default(),
                s("--phantomjs-wait"),
                item.phantomjs_wait.clone().unwrap_or_default(),
            ];
            if set(&item.no_phantomjs_smart_scroll) {
                phantomjs_args.push(s("--no-phantomjs-smart-scroll"));
            }
            log.push(format!("Setting PhantomJS args: {phantomjs_args:?}"));
            args.extend(phantomjs_args);
        }

        (args, log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (ItemData, WpullArgs) {
        let item = ItemData {
            cookie_jar: "/foobar/cookies.txt".into(),
            ident: Some("abc123".into()),
            item_dir: "/foobar".into(),
            url: "http://www.example.com".into(),
            warc_file_base: "/foobar/warc".into(),
            ..Default::default()
        };
        let args = WpullArgs {
            default_user_agent: "Default/1".into(),
            wpull_exe: "/bin/wpull".into(),
            phantomjs_exe: "/usr/bin/phantomjs".into(),
            finished_warcs_dir: "/lost+found/".into(),
            plugin_script: "/pipeline/wpull_plugin.py".into(),
        };
        (item, args)
    }

    fn joined(args: &WpullArgs, item: &ItemData) -> String {
        args.realize(item).0.join(" ")
    }

    #[test]
    fn user_agent_can_be_set() {
        let (mut item, args) = setup();
        item.user_agent = Some("Frobinator/20.1".into());
        assert!(joined(&args, &item).contains("-U Frobinator/20.1"));
    }

    #[test]
    fn uses_default_user_agent() {
        let (item, args) = setup();
        assert!(joined(&args, &item).contains("-U Default/1"));
        let mut item = item;
        item.user_agent = Some(String::new());
        assert!(joined(&args, &item).contains("-U Default/1"));
    }

    #[test]
    fn recursive_fetch_settings() {
        let (mut item, args) = setup();
        item.recursive = true;
        item.depth = Some("inf".into());
        let cmdline = joined(&args, &item);
        assert!(cmdline.contains("--recursive"));
        assert!(cmdline.contains("--level inf"));
    }

    #[test]
    fn nonrecursive_fetch_settings() {
        let (item, args) = setup();
        let cmdline = joined(&args, &item);
        assert!(!cmdline.contains("--recursive"));
        assert!(!cmdline.contains("--level inf"));
    }

    #[test]
    fn recursive_fetch_enables_linked_pages_and_requisites() {
        let (mut item, args) = setup();
        item.recursive = true;
        item.depth = Some("inf".into());
        assert!(joined(&args, &item).contains("--span-hosts-allow page-requisites,linked-pages"));
    }

    #[test]
    fn recursive_fetch_with_no_offsite_links_enables_requisites() {
        let (mut item, args) = setup();
        item.recursive = true;
        item.depth = Some("inf".into());
        item.no_offsite_links = Some("true".into());
        let cmdline = joined(&args, &item);
        assert!(cmdline.contains("--span-hosts-allow page-requisites"));
        assert!(!cmdline.contains("linked-pages"));
    }

    #[test]
    fn nonrecursive_fetch_enables_requisites() {
        let (item, args) = setup();
        let cmdline = joined(&args, &item);
        assert!(cmdline.contains("--span-hosts-allow page-requisites"));
        assert!(!cmdline.contains("linked-pages"));
    }

    #[test]
    fn url_files_are_read_with_dash_i() {
        let (mut item, args) = setup();
        item.source_url_file = Some("/foobar/urls.txt".into());
        let (a, _) = args.realize(&item);
        assert!(a.join(" ").contains("-i /foobar/urls.txt"));
        assert!(!a.contains(&item.url));
    }

    #[test]
    fn phantomjs_settings() {
        let (mut item, args) = setup();
        item.grabber = Some("phantomjs".into());
        item.phantomjs_scroll = Some("100".into());
        item.phantomjs_wait = Some("2.0".into());
        item.no_phantomjs_smart_scroll = Some("true".into());
        let (a, log) = args.realize(&item);
        assert!(a.join(" ").ends_with(
            "--phantomjs --phantomjs-scroll 100 --phantomjs-wait 2.0 --no-phantomjs-smart-scroll"
        ));
        assert_eq!(log[0], "Telling wpull to use PhantomJS.");
    }

    #[test]
    fn reddit_gets_the_over18_cookie() {
        let (mut item, args) = setup();
        item.url = "https://www.reddit.com/r/x".into();
        assert!(joined(&args, &item).contains("--header Cookie: over18=1"));
    }
}
