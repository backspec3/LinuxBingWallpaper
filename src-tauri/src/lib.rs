use reqwest;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

// 保存する壁紙の最大数。通常・スポットライトの画像を合算して管理する。
const MAX_SAVED_WALLPAPERS: usize = 20;

// 両タブの表示中画像を保持し、取得と整理を直列化する。
#[derive(Default)]
struct WallpaperCache {
    latest: Vec<PathBuf>,
    archive: Vec<PathBuf>,
}

type WallpaperCacheState = tauri::async_runtime::Mutex<WallpaperCache>;

struct SavedWallpaper {
    path: PathBuf,
    date: Option<String>,
    modified: SystemTime,
}

// ファイル名に含まれる YYYYMMDD を取り出す。日付がない旧形式のファイルは更新日時で扱う。
fn wallpaper_date_from_filename(filename: &str) -> Option<String> {
    let date = filename
        .strip_prefix("bing_wallpaper_")
        .or_else(|| filename.strip_prefix("bing_archive_"))?
        .strip_suffix(".jpg")?;

    if date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()) {
        Some(date.to_string())
    } else {
        None
    }
}

// 表示中画像を優先して残し、残りを日付順に合計20枚まで保持する。
fn cleanup_old_wallpapers(wallpaper_dir: &Path, protected_paths: &[PathBuf]) -> Result<(), String> {
    let mut saved_wallpapers = fs::read_dir(wallpaper_dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let filename = path.file_name()?.to_str()?;
            let is_saved_wallpaper = (filename.starts_with("bing_wallpaper_")
                || filename.starts_with("bing_archive_"))
                && filename.ends_with(".jpg");
            if !is_saved_wallpaper {
                return None;
            }

            let date = wallpaper_date_from_filename(filename);
            let modified = entry
                .metadata()
                .ok()?
                .modified()
                .unwrap_or(SystemTime::UNIX_EPOCH);

            Some(SavedWallpaper {
                path,
                date,
                modified,
            })
        })
        .collect::<Vec<_>>();

    // 保護対象を先頭にし、それ以外は日付・更新日時が新しい順に並べる。
    saved_wallpapers.sort_by(|left, right| {
        protected_paths.contains(&right.path)
            .cmp(&protected_paths.contains(&left.path))
            .then_with(|| right.date.cmp(&left.date))
            .then_with(|| right.modified.cmp(&left.modified))
    });

    for wallpaper in saved_wallpapers.into_iter().skip(MAX_SAVED_WALLPAPERS) {
        fs::remove_file(wallpaper.path).map_err(|e| e.to_string())?;
    }

    Ok(())
}

// フロントエンドに返す壁紙データの構造体
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Wallpaper {
    pub path: String,       // ローカルに保存された画像のファイルパス
    pub title: String,      // 画像のタイトル
    pub copyright: String,  // 著作権情報
    pub date: String,       // 画像の日付
    pub url: String,        // リモートの画像URL
}

// Bing APIから返される個々の画像データの構造体
#[derive(Serialize, Deserialize, Debug)]
struct BingImage {
    url: String,
    title: String,
    copyright: String,
    startdate: String,
}

// Bing APIのレスポンス全体の構造体
#[derive(Serialize, Deserialize, Debug)]
struct BingResponse {
    images: Vec<BingImage>,
}

// 最新のBing壁紙を取得するコマンド
#[tauri::command]
async fn fetch_new_wallpapers(state: tauri::State<'_, WallpaperCacheState>) -> Result<Vec<Wallpaper>, String> {
    let mut cache = state.lock().await;
    // Bingの公式APIエンドポイント（直近8日分の画像、日本市場向け）
    let api_url = "https://www.bing.com/HPImageArchive.aspx?format=js&idx=0&n=8&mkt=ja-JP";
    let client = reqwest::Client::new();
    let res = client.get(api_url).send().await.map_err(|e| e.to_string())?;
    let data: BingResponse = res.json().await.map_err(|e| e.to_string())?;

    // 保存先ディレクトリの設定 (デフォルトは ~/Pictures/BingWallpapers)
    let wallpaper_dir = dirs::picture_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap().join("Pictures"))
        .join("BingWallpapers");

    // ディレクトリが存在しない場合は作成する
    fs::create_dir_all(&wallpaper_dir).map_err(|e| e.to_string())?;

    let mut wallpapers = Vec::new();

    for img in data.images {
        // 画像の完全なURLを構築
        let image_url = format!("https://www.bing.com{}", img.url);
        // 保存するファイル名を生成（日付ベース）
        let filename = format!("bing_wallpaper_{}.jpg", img.startdate);
        let file_path = wallpaper_dir.join(&filename);

        // ファイルがまだ存在しない場合のみダウンロードして保存
        if !file_path.exists() {
            let img_bytes = client.get(&image_url).send().await.map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
            fs::write(&file_path, img_bytes).map_err(|e| e.to_string())?;
        }

        // フロントエンドに返すリストに追加
        wallpapers.push(Wallpaper {
            path: file_path.to_string_lossy().to_string(),
            title: img.title,
            copyright: img.copyright,
            date: img.startdate,
            url: image_url,
        });
    }

    let current_paths = wallpapers.iter().map(|wallpaper| PathBuf::from(&wallpaper.path)).collect::<Vec<_>>();
    let protected_paths = current_paths.iter()
        .chain(cache.archive.iter())
        .cloned()
        .collect::<Vec<_>>();
    cleanup_old_wallpapers(&wallpaper_dir, &protected_paths)?;
    cache.latest = current_paths;

    Ok(wallpapers)
}

// スポットライトのアーカイブ壁紙を取得するコマンド
#[tauri::command]
async fn fetch_spotlight_wallpapers(state: tauri::State<'_, WallpaperCacheState>) -> Result<Vec<Wallpaper>, String> {
    let mut cache = state.lock().await;
    // サードパーティのBing壁紙アーカイブAPIエンドポイント
    let archive_url = "https://bing.npanuhin.me/JP/ja.json";
    let client = reqwest::Client::new();
    let res = client.get(archive_url).send().await.map_err(|e| e.to_string())?;

    // JSONの配列をパース
    let data: Vec<serde_json::Value> = res.json().await.map_err(|e| e.to_string())?;

    // 保存先ディレクトリの設定
    let wallpaper_dir = dirs::picture_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap().join("Pictures"))
        .join("BingWallpapers");

    fs::create_dir_all(&wallpaper_dir).map_err(|e| e.to_string())?;

    let mut wallpapers = Vec::new();
    
    // 取得した画像リストからランダムに8枚を選択
    let mut selected_images = data;
    {
        use rand::seq::SliceRandom;
        let mut rng = rand::rng();
        selected_images.shuffle(&mut rng);
    }
    let selected_images = selected_images.into_iter().take(8);

    for img in selected_images {
        // URLが取得できない場合はスキップ
        let image_url = match img.get("url").and_then(|u| u.as_str()) {
            Some(u) => u.to_string(),
            None => continue,
        };
        
        // メタデータの取得（存在しない場合のフォールバックも設定）
        let title = img.get("title").and_then(|t| t.as_str()).unwrap_or("不明").to_string();
        let copyright = img.get("copyright").and_then(|c| c.as_str()).unwrap_or("").to_string();
        let date = img.get("date").and_then(|d| d.as_str()).unwrap_or("unknown").to_string();
        
        // ファイル名の生成
        let filename = format!("bing_archive_{}.jpg", date.replace("-", ""));
        let file_path = wallpaper_dir.join(&filename);

        // まだ存在しない場合のみダウンロードを試みる
        if !file_path.exists() {
            if let Ok(res) = client.get(&image_url).send().await {
                if let Ok(bytes) = res.bytes().await {
                    let _ = fs::write(&file_path, bytes);
                }
            }
        }

        // ファイルが正常に存在する場合のみリストに追加
        if file_path.exists() {
            wallpapers.push(Wallpaper {
                path: file_path.to_string_lossy().to_string(),
                title,
                copyright,
                date,
                url: image_url,
            });
        }
    }

    let current_paths = wallpapers.iter().map(|wallpaper| PathBuf::from(&wallpaper.path)).collect::<Vec<_>>();
    let protected_paths = current_paths.iter()
        .chain(cache.latest.iter())
        .cloned()
        .collect::<Vec<_>>();
    cleanup_old_wallpapers(&wallpaper_dir, &protected_paths)?;
    cache.archive = current_paths;

    Ok(wallpapers)
}

// KawaraWM の設定ファイルの場所。KawaraWM 本体と同じ順で探す。
fn kawarawm_config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("KAWARAWM_CONFIG") {
        return Some(PathBuf::from(path));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .map(|config| config.join("kawarawm").join("config.toml"))
}

// KawaraWM の [appearance] wallpaper だけを書き換える。コメントや他の設定は残す。
fn set_kawarawm_wallpaper(path: &str) -> Result<(), String> {
    let config_file = kawarawm_config_path().ok_or("KawaraWM config path not found")?;
    write_kawarawm_wallpaper(&config_file, path)
}

fn write_kawarawm_wallpaper(config_file: &Path, path: &str) -> Result<(), String> {
    let source = match fs::read_to_string(&config_file) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{}: {}", config_file.display(), error)),
    };
    let mut document = source
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("{}: {}", config_file.display(), e))?;

    let appearance = &mut document["appearance"];
    if appearance.is_none() {
        *appearance = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let appearance = appearance
        .as_table_like_mut()
        .ok_or("Invalid [appearance] table in KawaraWM config")?;
    match appearance.get_mut("wallpaper") {
        // 既にあれば値だけを差し替え、直前のコメントや行末コメントを残す
        Some(item) => {
            let decor = item.as_value().map(|value| value.decor().clone());
            *item = toml_edit::value(path);
            if let (Some(decor), Some(value)) = (decor, item.as_value_mut()) {
                *value.decor_mut() = decor;
            }
        }
        None => {
            appearance.insert("wallpaper", toml_edit::value(path));
        }
    }

    // 書きかけのファイルを KawaraWM が読まないよう、一時ファイルに書いてから置き換える
    if let Some(dir) = config_file.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut temp = config_file.as_os_str().to_os_string();
    temp.push(format!(".bingwallpaper-{}", std::process::id()));
    let temp = PathBuf::from(temp);
    let result = write_private_file(&temp, document.to_string().as_bytes())
        .and_then(|_| fs::rename(&temp, config_file));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e| format!("{}: {}", config_file.display(), e))
}

// KawaraWM と同じく、本人だけが読み書きできる権限で作る
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

// 選択した壁紙をデスクトップの背景として設定するコマンド。
// 反映に追加の操作が必要な環境では、その内容を表す文字列を返す。
#[tauri::command]
fn set_wallpaper(path: String, mut env: String) -> Result<String, String> {
    // デスクトップ環境が「自動検出」の場合の処理
    if env == "auto_detect" {
        // 環境変数から現在のデスクトップ環境を推測
        let xdg = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        let desktop_session = std::env::var("DESKTOP_SESSION").unwrap_or_default().to_lowercase();

        if xdg.contains("kawarawm") || desktop_session.contains("kawarawm") {
            env = "kawarawm".to_string();
        } else if xdg.contains("gnome") || desktop_session.contains("gnome") {
            env = "gnome".to_string();
        } else if xdg.contains("kde") || xdg.contains("plasma") || desktop_session.contains("plasma") {
            env = "kde".to_string();
        } else if xdg.contains("xfce") || desktop_session.contains("xfce") {
            env = "xfce".to_string();
        } else if xdg.contains("cosmic") || desktop_session.contains("cosmic") {
            env = "cosmic".to_string();
        } else {
            env = "other".to_string();
        }
    }

    // 各デスクトップ環境に応じた壁紙設定コマンドを実行
    match env.as_str() {
        "gnome" => {
            // GNOME環境：ライトモード用とダークモード用の両方に壁紙を設定
            Command::new("gsettings")
                .args(&["set", "org.gnome.desktop.background", "picture-uri", &format!("file://{}", path)])
                .output()
                .map_err(|e| e.to_string())?;
            Command::new("gsettings")
                .args(&["set", "org.gnome.desktop.background", "picture-uri-dark", &format!("file://{}", path)])
                .output()
                .map_err(|e| e.to_string())?;
        },
        "kde" => {
            // KDE Plasma環境
            Command::new("plasma-apply-wallpaperimage")
                .arg(&path)
                .output()
                .map_err(|e| e.to_string())?;
        },
        "xfce" => {
            // XFCE環境：xfconf-queryを使用して設定を書き換える
            let output = Command::new("xfconf-query")
                .args(&["-c", "xfce4-desktop", "-l"])
                .output()
                .map_err(|e| e.to_string())?;

            let output_str = String::from_utf8_lossy(&output.stdout);
            let mut found = false;
            
            // プロパティリストから "last-image" を探して更新
            for line in output_str.lines() {
                if line.contains("last-image") {
                    let _ = Command::new("xfconf-query")
                        .args(&["-c", "xfce4-desktop", "-p", line, "-s", &path])
                        .output();
                    found = true;
                }
            }
            
            if !found {
                return Err("XFCE wallpaper properties not found. Fallback needed.".to_string());
            }
        },
        "cosmic" => {
            // COSMIC環境：設定ファイルを直接パース・書き換えしてリロードさせる
            let config_dir = dirs::home_dir().unwrap().join(".config").join("cosmic").join("com.system76.CosmicBackground").join("v1");
            let config_file = config_dir.join("all");
            
            if config_file.exists() {
                if let Ok(content) = fs::read_to_string(&config_file) {
                    let re = regex::Regex::new(r#"source:\s*Path\(".*?"\)"#).unwrap();
                    let new_content = re.replace(&content, format!("source: Path(\"{}\")", path).as_str());
                    let _ = fs::write(&config_file, new_content.as_bytes());
                    // 変更を適用するために cosmic-bg をリロード
                    let _ = Command::new("killall").args(&["-HUP", "cosmic-bg"]).output();
                }
            } else {
                 return Err("COSMIC config not found".to_string());
            }
        },
        "kawarawm" => {
            // KawaraWM：設定ファイルを書き換える。KawaraWM が保存を検知して反映する（古い版では Super+Alt+R が必要）
            set_kawarawm_wallpaper(&path)?;
            return Ok("kawarawm_reload".to_string());
        },
        _ => { 
            // その他の環境（フォールバック）：汎用的な画像ビューア「feh」を使用して背景を設定
            let _ = Command::new("feh")
                .args(&["--bg-scale", &path])
                .output()
                .map_err(|e| format!("Feh fallback failed: {}", e))?;
        }
    }
    
    Ok("done".to_string())
}

// 壁紙が保存されているフォルダを開くコマンド
#[tauri::command]
async fn open_wallpaper_dir() -> Result<(), String> {
    let wallpaper_dir = dirs::picture_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap().join("Pictures"))
        .join("BingWallpapers");
    
    // フォルダが存在しない場合は作成
    if !wallpaper_dir.exists() {
        fs::create_dir_all(&wallpaper_dir).map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "linux")]
    {
        // Linuxの標準コマンド xdg-open を使ってフォルダを開く
        Command::new("xdg-open")
            .arg(&wallpaper_dir)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

// アプリケーションのエントリーポイント
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(WallpaperCacheState::default())
        // ブラウザなどの外部リンクを開くためのプラグインを初期化
        .plugin(tauri_plugin_opener::init())
        // フロントエンドから呼び出せるコマンドを登録
        .invoke_handler(tauri::generate_handler![
            fetch_new_wallpapers,
            fetch_spotlight_wallpapers,
            set_wallpaper,
            open_wallpaper_dir
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{cleanup_old_wallpapers, wallpaper_date_from_filename, write_kawarawm_wallpaper};
    use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};

    #[test]
    fn cleanup_preserves_both_tabs_and_limits_cache_to_twenty() {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("bing-cache-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let archive = (1..=8).map(|day| dir.join(format!("bing_archive_202401{day:02}.jpg"))).collect::<Vec<PathBuf>>();
        let latest = (1..=8).map(|day| dir.join(format!("bing_wallpaper_202611{day:02}.jpg"))).collect::<Vec<PathBuf>>();
        let old = (1..=20).map(|day| dir.join(format!("bing_archive_202610{day:02}.jpg"))).collect::<Vec<PathBuf>>();
        let protected = archive.iter().chain(latest.iter()).cloned().collect::<Vec<_>>();
        for path in protected.iter().chain(old.iter()) {
            fs::write(path, b"test").unwrap();
        }
        let unrelated = dir.join("personal.jpg");
        fs::write(&unrelated, b"keep").unwrap();
        cleanup_old_wallpapers(&dir, &protected).unwrap();
        assert!(protected.iter().all(|path| path.exists()));
        assert!(old[..16].iter().all(|path| !path.exists()));
        assert!(old[16..].iter().all(|path| path.exists()));
        assert!(unrelated.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 21);
        // アーカイブを再取得した場合、前回分は整理対象になる。
        let replacement = dir.join("bing_archive_20230101.jpg");
        fs::write(&replacement, b"test").unwrap();
        let next = latest.into_iter().chain([replacement.clone()]).collect::<Vec<_>>();
        cleanup_old_wallpapers(&dir, &next).unwrap();
        assert!(next.iter().all(|path| path.exists()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 21);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cleanup_without_protection_keeps_newest_twenty() {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("bing-unprotected-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for day in 1..=22 {
            fs::write(dir.join(format!("bing_wallpaper_202610{day:02}.jpg")), b"test").unwrap();
        }
        cleanup_old_wallpapers(&dir, &[]).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 20);
        assert!(!dir.join("bing_wallpaper_20261001.jpg").exists());
        assert!(dir.join("bing_wallpaper_20261022.jpg").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extracts_dates_from_managed_wallpaper_filenames() {
        assert_eq!(
            wallpaper_date_from_filename("bing_wallpaper_20260809.jpg").as_deref(),
            Some("20260809")
        );
        assert_eq!(
            wallpaper_date_from_filename("bing_archive_20200102.jpg").as_deref(),
            Some("20200102")
        );
        assert_eq!(
            wallpaper_date_from_filename("bing_archive_unknown.jpg"),
            None
        );
    }

    #[test]
    fn kawarawm_keeps_comments_and_other_settings() {
        let dir = std::env::temp_dir().join(format!("bingwall-kawara-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        fs::write(
            &config,
            "# comment\n[general]\ngap = 4\n\n[appearance]\n# wallpaper_mode = \"fill\"\nwallpaper = \"/old.jpg\"\nborder_width = 3\n",
        )
        .unwrap();

        write_kawarawm_wallpaper(&config, "/new path/画像.jpg").unwrap();
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.contains("# comment"));
        assert!(text.contains("gap = 4"));
        assert!(text.contains("# wallpaper_mode = \"fill\""));
        assert!(text.contains("wallpaper = \"/new path/画像.jpg\""));
        assert!(text.contains("border_width = 3"));
        assert!(!text.contains("/old.jpg"));

        // 設定ファイルがなければ [appearance] ごと作る
        let fresh = dir.join("sub").join("config.toml");
        write_kawarawm_wallpaper(&fresh, "/a.jpg").unwrap();
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "[appearance]\nwallpaper = \"/a.jpg\"\n");

        fs::remove_dir_all(&dir).unwrap();
    }
}
