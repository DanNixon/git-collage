use git2::{Repository, Signature, Time};
use insta::Settings;
use insta_cmd::{assert_cmd_snapshot, get_cargo_bin};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;
use url::Url;

struct TestEnv {
    temp_dir: TempDir,
}

impl TestEnv {
    fn new() -> Self {
        Self {
            temp_dir: TempDir::new().expect("failed to create temp dir"),
        }
    }

    fn root(&self) -> &Path {
        self.temp_dir.path()
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(get_cargo_bin("git-collage"));
        cmd.current_dir(self.root());
        cmd.env("RAYON_NUM_THREADS", "1");
        cmd.env("RUST_LOG", "info");
        cmd.env("NO_COLOR", "1");
        cmd
    }

    fn settings(&self) -> Settings {
        let mut settings = Settings::clone_current();
        let root_str = self.root().display().to_string();
        let root_url = Url::from_directory_path(self.root()).unwrap().to_string();
        let root_url_trimmed = root_url.trim_end_matches('/').to_string();

        // Replace file:// URLs and raw temp directory paths
        settings.add_filter(&regex::escape(&root_url_trimmed), "file://[TEMP_DIR]");
        settings.add_filter(&regex::escape(&root_str), "[TEMP_DIR]");

        // Redact env_logger timestamps like [2026-12-31T12:00:00Z INFO  git_collage...]
        settings.add_filter(
            r"\[\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\s+",
            "[TIMESTAMP ",
        );

        // Redact RefStatusReport timestamps (e.g. 2026-12-31T12:00:00+00:00)
        // Wait: in mirror.rs, current_timestamp comes from the reflog committer timestamp!
        // Since libgit2 uses the current wall-clock time when writing reflog entries in `repo.reference(...)`,
        // the timestamp in `[new] <oid> <timestamp> : <ref>` will be the current wall-clock time!
        settings.add_filter(
            r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[+-]\d{2}:\d{2}",
            "[COMMIT_TIME]",
        );

        settings
    }

    fn write_file(&self, rel_path: &str, content: &str) -> PathBuf {
        let path = self.root().join(rel_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn create_source_repo(&self, rel_path: &str) -> PathBuf {
        let repo_path = self.root().join(rel_path);
        fs::create_dir_all(&repo_path).unwrap();
        let repo = Repository::init(&repo_path).unwrap();

        // Set deterministic user config for any local operations
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Test User").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();

        let sig = Signature::new(
            "Test User",
            "test@example.com",
            &Time::new(1_700_000_000, 0),
        )
        .unwrap();

        // Create initial commit on refs/heads/main
        let mut index = repo.index().unwrap();
        fs::write(repo_path.join("README.md"), "hello world\n").unwrap();
        index.add_path(Path::new("README.md")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();

        let commit_oid = repo
            .commit(
                Some("refs/heads/main"),
                &sig,
                &sig,
                "Initial commit",
                &tree,
                &[],
            )
            .unwrap();
        let commit = repo.find_commit(commit_oid).unwrap();

        // Create an unmatched branch `refs/heads/feature`
        repo.branch("feature", &commit, false).unwrap();

        // Create a lightweight tag `refs/tags/v1.0.0`
        repo.tag_lightweight("v1.0.0", commit.as_object(), false)
            .unwrap();

        repo_path
    }

    fn advance_branch(&self, rel_path: &str, branch_ref: &str, file_name: &str, content: &str) {
        let repo_path = self.root().join(rel_path);
        let repo = Repository::open(&repo_path).unwrap();
        let sig = Signature::new(
            "Test User",
            "test@example.com",
            &Time::new(1_700_000_100, 0),
        )
        .unwrap();

        let parent_commit = repo
            .find_reference(branch_ref)
            .unwrap()
            .peel_to_commit()
            .unwrap();

        let mut index = repo.index().unwrap();
        fs::write(repo_path.join(file_name), content).unwrap();
        index.add_path(Path::new(file_name)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();

        repo.commit(
            Some(branch_ref),
            &sig,
            &sig,
            "Second commit",
            &tree,
            &[&parent_commit],
        )
        .unwrap();
    }
}

#[test]
fn cli_help() {
    let env = TestEnv::new();
    env.settings().bind(|| {
        assert_cmd_snapshot!(env.cmd().arg("--help"));
    });
}

#[test]
fn missing_config_fails() {
    let env = TestEnv::new();
    env.settings().bind(|| {
        assert_cmd_snapshot!(env.cmd().args(["-c", "nonexistent.toml", "ls"]));
    });
}

#[test]
fn invalid_config_toml_fails() {
    let env = TestEnv::new();
    env.write_file("bad.toml", "not_valid_toml = [unclosed");
    env.settings().bind(|| {
        assert_cmd_snapshot!(env.cmd().args(["-c", "bad.toml", "ls"]));
    });
}

#[test]
fn ls_static_list_with_filters() {
    let env = TestEnv::new();
    env.write_file(
        "config.toml",
        r#"
path = 'mirrors/misc'

[[ref_matchers.rules]]
type = 'exact'
expr = 'refs/heads/main'

[source]
type = 'static_list'

[[source.repos]]
git_url = 'https://github.com/example/repo-one'
path = 'custom-one.git'

[[source.repos]]
git_url = 'https://github.com/example/repo-two'

[[source.repos]]
git_url = 'https://github.com/example/blocked-repo'

[[source.repos]]
git_url = 'https://github.com/other-org/ignored-repo'

[[repo_filters.filters]]
type = 'blocklist'
urls = ['https://github.com/example/blocked-repo']

[[repo_filters.filters]]
type = 'url_path_prefix'
prefixes = ['/example']
"#,
    );

    env.settings().bind(|| {
        assert_cmd_snapshot!(env.cmd().args(["-c", "config.toml", "ls"]));
    });
}

#[test]
fn ls_config_directory_and_duplicates() {
    let env = TestEnv::new();
    env.write_file(
        "conf.d/01-first.toml",
        r#"
path = 'mirrors/first'

[[ref_matchers.rules]]
type = 'exact'
expr = 'refs/heads/main'

[source]
type = 'static_list'

[[source.repos]]
git_url = 'https://github.com/example/alpha'
"#,
    );
    env.write_file("conf.d/ignored.txt", "not a toml file");

    env.settings().bind(|| {
        // Pass both the directory and the explicit file inside it to test duplicate detection
        assert_cmd_snapshot!(
            env.cmd()
                .args(["-c", "conf.d/01-first.toml", "-c", "conf.d", "ls"])
        );
    });
}

#[test]
fn mirror_lifecycle_and_selective_refs() {
    let env = TestEnv::new();
    let upstream_path = env.create_source_repo("upstream/project.git");
    let upstream_url = Url::from_file_path(&upstream_path).unwrap();

    env.write_file(
        "config.toml",
        &format!(
            r#"
path = 'mirrors'

[[ref_matchers.rules]]
type = 'exact'
expr = 'refs/heads/main'
[[ref_matchers.rules]]
type = 'regex'
expr = 'refs/tags/.*'

[source]
type = 'static_list'

[[source.repos]]
git_url = '{upstream_url}'
path = 'project.git'
"#
        ),
    );

    // 1. Initial mirror: should report [new] for refs/heads/main and refs/tags/v1.0.0
    env.settings().bind(|| {
        assert_cmd_snapshot!(
            "mirror_initial",
            env.cmd().args(["-c", "config.toml", "mirror"])
        );
    });

    // Verify refs in the bare mirror repository
    let mirror_repo = Repository::open(env.root().join("mirrors/project.git")).unwrap();
    assert!(mirror_repo.is_bare());
    assert!(mirror_repo.find_reference("refs/heads/main").is_ok());
    assert!(mirror_repo.find_reference("refs/tags/v1.0.0").is_ok());
    assert!(
        mirror_repo.find_reference("refs/heads/feature").is_err(),
        "unmatched branch 'refs/heads/feature' should not be mirrored"
    );

    // 2. Second mirror without upstream changes: should report [nop]
    env.settings().bind(|| {
        assert_cmd_snapshot!(
            "mirror_noop",
            env.cmd().args(["-c", "config.toml", "mirror"])
        );
    });

    // 3. Advance upstream main branch and mirror again: should report [chg] on main and [nop] on tag
    env.advance_branch(
        "upstream/project.git",
        "refs/heads/main",
        "README.md",
        "updated\n",
    );
    env.settings().bind(|| {
        assert_cmd_snapshot!(
            "mirror_updated",
            env.cmd().args(["-c", "config.toml", "mirror"])
        );
    });
}

#[test]
fn stale_identifies_unmanaged_repos() {
    let env = TestEnv::new();
    let upstream_path = env.create_source_repo("upstream/project.git");
    let upstream_url = Url::from_file_path(&upstream_path).unwrap();

    env.write_file(
        "config.toml",
        &format!(
            r#"
path = 'mirrors'

[[ref_matchers.rules]]
type = 'exact'
expr = 'refs/heads/main'

[source]
type = 'static_list'

[[source.repos]]
git_url = '{upstream_url}'
path = 'managed.git'
"#
        ),
    );

    // Mirror the managed repo
    let output = env
        .cmd()
        .args(["-c", "config.toml", "mirror"])
        .output()
        .unwrap();
    assert!(output.status.success());

    // Create an unmanaged bare repository inside `mirrors/`
    Repository::init_bare(env.root().join("mirrors/unmanaged.git")).unwrap();

    env.settings().bind(|| {
        assert_cmd_snapshot!(env.cmd().args(["-c", "config.toml", "stale", "mirrors"]));
    });
}

#[test]
fn gc_runs_on_mirrors() {
    let env = TestEnv::new();
    let upstream_path = env.create_source_repo("upstream/project.git");
    let upstream_url = Url::from_file_path(&upstream_path).unwrap();

    env.write_file(
        "config.toml",
        &format!(
            r#"
path = 'mirrors'

[[ref_matchers.rules]]
type = 'exact'
expr = 'refs/heads/main'

[source]
type = 'static_list'

[[source.repos]]
git_url = '{upstream_url}'
path = 'project.git'
"#
        ),
    );

    let output = env
        .cmd()
        .args(["-c", "config.toml", "mirror"])
        .output()
        .unwrap();
    assert!(output.status.success());

    env.settings().bind(|| {
        assert_cmd_snapshot!(env.cmd().args(["-c", "config.toml", "gc"]));
    });
}
