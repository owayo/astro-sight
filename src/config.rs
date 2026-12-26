//! 設定ファイルの読み込みと生成。

use anyhow::{Context, Result};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::output::OutputFormat;

mod swift_protocols;
pub use swift_protocols::SwiftProtocolMethods;
pub(crate) use swift_protocols::{SwiftProtocolMethod, compact_type};

/// 実行時に使う設定。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// デバッグログをファイルに出力するかどうか。
    pub debug: bool,

    /// ログディレクトリのパス。
    pub log_path: PathBuf,

    /// 既定の出力フォーマット (`json` / `toon` / `auto`)。
    /// CLI の `--format` が指定されればそちらが優先される。
    pub format: OutputFormat,

    /// Directory scans omit files declared as generated unless explicitly included.
    pub skip_generated: bool,
    /// Swift の外部 protocol が呼ぶメソッドの追加要件。
    pub swift_protocol_methods: SwiftProtocolMethods,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            debug: false,
            log_path: default_log_path(),
            format: OutputFormat::Json,
            skip_generated: true,
            swift_protocol_methods: SwiftProtocolMethods::default(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    debug: Option<bool>,
    log_path: Option<PathBuf>,
    format: Option<OutputFormat>,
    skip_generated: Option<bool>,
    swift_protocol_methods: Option<SwiftProtocolMethods>,
}

/// デフォルトのログ出力先: ~/.config/astro-sight/logs
fn default_log_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("astro-sight")
        .join("logs")
}

/// 先頭の `~` または `~/` をユーザーのホームディレクトリへ展開する。
fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    } else if let Some(rest) = s.strip_prefix("~/") {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else {
        path.to_path_buf()
    }
}

/// 設定ファイルの読み書きを扱うサービス。
pub struct ConfigService;

impl ConfigService {
    /// デフォルトの設定ファイルパスを返す。
    pub fn default_path() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".config")
            .join("astro-sight")
            .join("config.toml")
    }

    /// 設定ファイルを読み込む。
    ///
    /// `path` が `None` の場合はデフォルトパスを使う。
    /// ファイルが存在しない場合はデフォルト設定を返す。
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let path = path.map(PathBuf::from).unwrap_or_else(Self::default_path);
        let config_dir = path.parent();

        if !path.exists() {
            // ファイルは自動生成せず、既定値だけを返す。
            let mut config = Config::default();
            if let Some(dir) = config_dir {
                config.log_path = dir.join("logs");
            }
            return Ok(config);
        }

        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;

        let raw: RawConfig = toml::from_str(&content).map_err(|error| {
            // CLI が表示する外側のエラーには、設定行を含めずに解析理由を載せる。
            let message = format!(
                "Failed to parse config file: {}: {}",
                path.display(),
                error.message()
            );
            anyhow::Error::new(error).context(message)
        })?;

        // log_path は明示指定と未指定を区別する。値の一致で判定すると、
        // ユーザーが既定パスを明示した場合に未指定扱いしてしまう。
        let log_path = match raw.log_path {
            Some(path) => expand_tilde(&path),
            None => config_dir
                .map(|dir| dir.join("logs"))
                .unwrap_or_else(default_log_path),
        };

        Ok(Config {
            debug: raw.debug.unwrap_or(false),
            log_path,
            format: raw.format.unwrap_or_default(),
            skip_generated: raw.skip_generated.unwrap_or(true),
            swift_protocol_methods: raw.swift_protocol_methods.unwrap_or_default(),
        })
    }

    /// デフォルトパスに設定ファイルを生成する。
    pub fn generate_default() -> Result<()> {
        Self::generate_at(&Self::default_path())
    }

    /// 指定パスに設定ファイルを生成する。
    pub fn generate_at(path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create config directory: {}", parent.display())
            })?;
        }

        let content = Self::default_config_content();
        fs::write(path, content)
            .with_context(|| format!("Failed to write config file: {}", path.display()))?;

        Ok(())
    }

    /// コメント付きのデフォルト設定内容を生成する。
    fn default_config_content() -> String {
        r#"# astro-sight 設定ファイル
# https://github.com/owayo/astro-sight

# デバッグログをファイルに出力する (デフォルト: false)
debug = false

# ログディレクトリのパス (デフォルト: ~/.config/astro-sight/logs)
# log_path = "~/.config/astro-sight/logs"

# 既定の出力フォーマット: "json" | "toon" | "auto" (デフォルト: json)
# toon = Token-Oriented Object Notation v3 (https://toonformat.dev/)。
#        同じ内容を少ないトークン数で表現でき、LLM へ渡す用途に向く。
# auto = json と toon のうち、その出力で推定トークン数が小さい方を自動で選ぶ
#        (文字数 + 行数罰則。BPE では改行とインデントが 1 行あたり 1 トークンほど掛かる)。
# CLI の --format はこの設定より優先される。
# session / review --hook / impact --hook / エラー出力は行指向 JSON の契約が
# あるため、この設定に関わらず常に JSON。
format = "json"

# 生成ファイルをディレクトリ走査から除外する (デフォルト: true)。
# 除外件数は refs / symbols --dir の skipped フィールドに出力される。
# dead-code では dead 判定の候補からだけ外し (中の参照は常に数える)、
# 件数を generated_candidates_skipped フィールドに出力する。
# CLI の --include-generated はこの設定より優先される。
skip_generated = true

# 外部 Swift protocol のメソッドを dead/test_only 候補から外す追加要件。
# 名前だけで helper を除かないよう、引数ラベル・型・戻り型をすべて指定する。
# [[swift_protocol_methods]]
# protocol = "Acme.RefreshDelegate"
# method = "refresh"
# labels = ["_"]
# parameter_types = ["Swift.String"]
# return_type = "Swift.Void"
# static = false
"#
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_path_ends_with_config_toml() {
        let path = ConfigService::default_path();
        assert!(path.ends_with("astro-sight/config.toml"));
    }

    #[test]
    fn test_default_path_contains_dot_config() {
        let path = ConfigService::default_path();
        let path_str = path.to_string_lossy();
        assert!(
            path_str.contains(".config"),
            "Path should contain .config: {path_str}",
        );
    }

    #[test]
    fn test_generate_at_creates_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("test_config.toml");

        ConfigService::generate_at(&config_path).unwrap();

        assert!(config_path.exists());
        let content = fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("debug = false"));
        assert!(content.contains("log_path"));
    }

    #[test]
    fn test_generate_at_creates_parent_dirs() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("nested").join("dir").join("config.toml");

        ConfigService::generate_at(&config_path).unwrap();

        assert!(config_path.exists());
    }

    #[test]
    fn test_load_returns_defaults_when_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("nonexistent.toml");

        let config = ConfigService::load(Some(&config_path)).unwrap();

        // ファイルを作らず既定値だけを返す。
        assert!(!config_path.exists());
        assert!(!config.debug);
        assert_eq!(config.log_path, dir.path().join("logs"));
    }

    #[test]
    fn test_load_parses_existing_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");

        fs::write(&config_path, "debug = true\n").unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert!(config.debug);
    }

    #[test]
    fn test_format_defaults_to_json() {
        assert_eq!(Config::default().format, OutputFormat::Json);

        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, "debug = false\n").unwrap();
        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert_eq!(config.format, OutputFormat::Json);

        // ファイル自体が無い場合も既定は json。
        let missing = dir.path().join("missing.toml");
        assert_eq!(
            ConfigService::load(Some(&missing)).unwrap().format,
            OutputFormat::Json
        );
    }

    #[test]
    fn test_load_rejects_unknown_root_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        for (key, content) in [
            ("formt", "formt = \"toon\"\n"),
            (
                "skip_genrated",
                "format = \"toon\"\nskip_genrated = false\n",
            ),
            ("debg", "debg = 'private-setting-value'\n"),
            ("unknown_table", "[unknown_table]\ndebug = true\n"),
        ] {
            fs::write(&config_path, content).unwrap();
            let err = ConfigService::load(Some(&config_path)).unwrap_err();
            let (_, message) = crate::commands::classify_error(&err);
            assert!(message.contains(key), "{message}");
            assert!(message.contains("config.toml"), "{message}");
            assert!(!message.contains("private-setting-value"), "{message}");
        }
    }

    #[test]
    fn test_load_format_toon() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, "format = \"toon\"\n").unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert_eq!(config.format, OutputFormat::Toon);
        assert!(!config.debug);
        assert!(config.skip_generated);
        assert_eq!(config.log_path, dir.path().join("logs"));
    }

    #[test]
    fn test_load_format_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, "format = \"auto\"\n").unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert_eq!(config.format, OutputFormat::Auto);
    }

    #[test]
    fn test_load_unknown_format_returns_error() {
        // 未知の値を黙って json に倒すと、設定したつもりの形式で出ない事故になる。
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, "format = \"yaml\"\n").unwrap();

        assert!(ConfigService::load(Some(&config_path)).is_err());
    }

    #[test]
    fn test_generated_config_round_trips() {
        // 生成した既定設定がそのまま読み戻せること (コメント例が構文エラーでない)。
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        ConfigService::generate_at(&config_path).unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert_eq!(config.format, OutputFormat::Json);
        assert!(!config.debug);
        assert!(config.skip_generated);
    }

    #[test]
    fn test_load_invalid_toml_returns_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("bad.toml");

        fs::write(&config_path, "not valid [[[").unwrap();

        let result = ConfigService::load(Some(&config_path));
        assert!(result.is_err());
    }

    #[test]
    fn test_default_config_content_has_all_fields() {
        let content = ConfigService::default_config_content();
        assert!(content.contains("debug = false"));
        assert!(content.contains("log_path"));
        assert!(content.contains("skip_generated = true"));
    }

    #[test]
    fn test_load_skip_generated_false() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(&config_path, "skip_generated = false\n").unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert!(!config.skip_generated);
    }

    #[test]
    fn test_load_custom_log_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");

        fs::write(
            &config_path,
            "debug = true\nlog_path = \"/tmp/astro-logs\"\n",
        )
        .unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert!(config.debug);
        assert_eq!(config.log_path, PathBuf::from("/tmp/astro-logs"));
    }

    #[test]
    fn test_load_missing_log_path_uses_config_dir_logs() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("nested").join("config.toml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        fs::write(&config_path, "debug = true\n").unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert_eq!(config.log_path, config_path.parent().unwrap().join("logs"));
    }

    #[test]
    fn test_load_explicit_default_log_path_is_respected_for_custom_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("nested").join("config.toml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let explicit = default_log_path();

        // TOML のリテラル文字列 ('...') で書く。基本文字列 ("...") だと Windows のパスの `\U` などが
        // エスケープとして解釈され、設定ファイルの parse に失敗する
        fs::write(
            &config_path,
            format!("debug = true\nlog_path = '{}'\n", explicit.display()),
        )
        .unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        assert_eq!(config.log_path, explicit);
    }

    #[test]
    fn test_expand_tilde_home() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_tilde(Path::new("~")), home);
        assert_eq!(expand_tilde(Path::new("~/tmp")), home.join("tmp"));
        assert_eq!(
            expand_tilde(Path::new("~/a/b/c")),
            home.join("a").join("b").join("c"),
        );
    }

    #[test]
    fn test_expand_tilde_no_op() {
        assert_eq!(
            expand_tilde(Path::new("/tmp/logs")),
            PathBuf::from("/tmp/logs"),
        );
        assert_eq!(
            expand_tilde(Path::new("relative/path")),
            PathBuf::from("relative/path"),
        );
    }

    #[test]
    fn test_load_tilde_log_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");

        fs::write(&config_path, "debug = true\nlog_path = \"~/tmp\"\n").unwrap();

        let config = ConfigService::load(Some(&config_path)).unwrap();
        let home = dirs::home_dir().unwrap();
        assert_eq!(config.log_path, home.join("tmp"));
    }
}
