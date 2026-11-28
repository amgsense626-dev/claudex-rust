use crate::i18n::locale::Locale;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

static TRANSLATIONS: OnceLock<TranslationData> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct TranslationData {
    data: HashMap<String, Value>,
}

impl TranslationData {
    fn new() -> Self {
        Self {
            data: HashMap::new(),
        }
    }

    fn insert_locale(&mut self, locale: Locale, translations: Value) {
        let key = locale.code().to_string();
        self.data.insert(key, translations);
    }

    fn get(&self, locale: Locale, key: &str) -> Option<String> {
        let locale_key = locale.code();
        self.data
            .get(locale_key)
            .and_then(|locale_data| {
                let parts: Vec<&str> = key.split('.').collect();
                let mut current = locale_data;

                for part in parts {
                    current = &current[part];
                    if current.is_null() {
                        return None;
                    }
                }

                current.as_str().map(|s| s.to_string())
            })
    }
}

pub struct TranslationLoader;

impl TranslationLoader {
    pub fn new() -> Result<Self> {
        Self::load_all_translations()?;
        Ok(Self)
    }

    fn load_all_translations() -> Result<()> {
        TRANSLATIONS.get_or_try_init(|| {
            let mut data = TranslationData::new();

            data.insert_locale(Locale::English, Self::english_translations());
            data.insert_locale(Locale::ChineseSimplified, Self::chinese_translations());
            data.insert_locale(Locale::Japanese, Self::japanese_translations());
            data.insert_locale(Locale::Spanish, Self::spanish_translations());

            Ok(data)
        })?;

        Ok(())
    }

    pub fn get(&self, locale: Locale, key: &str) -> Option<String> {
        TRANSLATIONS
            .get()
            .and_then(|trans| trans.get(locale, key))
    }

    fn english_translations() -> Value {
        json!({
            "app": {
                "title": "Claude Code",
                "description": "AI-powered development environment"
            },
            "menu": {
                "file": "File",
                "edit": "Edit",
                "view": "View",
                "help": "Help",
                "settings": "Settings",
                "language": "Language"
            },
            "dialog": {
                "confirm": "Confirm",
                "cancel": "Cancel",
                "ok": "OK",
                "yes": "Yes",
                "no": "No",
                "close": "Close"
            },
            "messages": {
                "welcome": "Welcome to Claude Code",
                "loading": "Loading...",
                "error": "Error",
                "success": "Success",
                "warning": "Warning",
                "info": "Information"
            },
            "auth": {
                "login": "Login",
                "logout": "Logout",
                "signin": "Sign In",
                "signout": "Sign Out",
                "password": "Password",
                "email": "Email",
                "remember_me": "Remember me"
            },
            "session": {
                "new_session": "New Session",
                "open_session": "Open Session",
                "close_session": "Close Session",
                "save_session": "Save Session",
                "unsaved_changes": "You have unsaved changes"
            },
            "time": {
                "just_now": "Just now",
                "one_minute_ago": "1 minute ago",
                "minutes_ago": "{minutes} minutes ago",
                "one_hour_ago": "1 hour ago",
                "hours_ago": "{hours} hours ago",
                "one_day_ago": "1 day ago",
                "days_ago": "{days} days ago"
            }
        })
    }

    fn chinese_translations() -> Value {
        json!({
            "app": {
                "title": "Claude Code",
                "description": "AI 驱动的开发环境"
            },
            "menu": {
                "file": "文件",
                "edit": "编辑",
                "view": "查看",
                "help": "帮助",
                "settings": "设置",
                "language": "语言"
            },
            "dialog": {
                "confirm": "确认",
                "cancel": "取消",
                "ok": "确定",
                "yes": "是",
                "no": "否",
                "close": "关闭"
            },
            "messages": {
                "welcome": "欢迎来到 Claude Code",
                "loading": "加载中...",
                "error": "错误",
                "success": "成功",
                "warning": "警告",
                "info": "信息"
            },
            "auth": {
                "login": "登录",
                "logout": "登出",
                "signin": "登录",
                "signout": "登出",
                "password": "密码",
                "email": "邮箱",
                "remember_me": "记住我"
            },
            "session": {
                "new_session": "新建会话",
                "open_session": "打开会话",
                "close_session": "关闭会话",
                "save_session": "保存会话",
                "unsaved_changes": "您有未保存的更改"
            },
            "time": {
                "just_now": "刚刚",
                "one_minute_ago": "1 分钟前",
                "minutes_ago": "{minutes} 分钟前",
                "one_hour_ago": "1 小时前",
                "hours_ago": "{hours} 小时前",
                "one_day_ago": "1 天前",
                "days_ago": "{days} 天前"
            }
        })
    }

    fn japanese_translations() -> Value {
        json!({
            "app": {
                "title": "Claude Code",
                "description": "AI駆動の開発環境"
            },
            "menu": {
                "file": "ファイル",
                "edit": "編集",
                "view": "表示",
                "help": "ヘルプ",
                "settings": "設定",
                "language": "言語"
            },
            "dialog": {
                "confirm": "確認",
                "cancel": "キャンセル",
                "ok": "OK",
                "yes": "はい",
                "no": "いいえ",
                "close": "閉じる"
            },
            "messages": {
                "welcome": "Claude Codeへようこそ",
                "loading": "読み込み中...",
                "error": "エラー",
                "success": "成功",
                "warning": "警告",
                "info": "情報"
            },
            "auth": {
                "login": "ログイン",
                "logout": "ログアウト",
                "signin": "サインイン",
                "signout": "サインアウト",
                "password": "パスワード",
                "email": "メール",
                "remember_me": "記憶しておく"
            },
            "session": {
                "new_session": "新しいセッション",
                "open_session": "セッションを開く",
                "close_session": "セッションを閉じる",
                "save_session": "セッションを保存",
                "unsaved_changes": "保存されていない変更があります"
            },
            "time": {
                "just_now": "たった今",
                "one_minute_ago": "1分前",
                "minutes_ago": "{minutes}分前",
                "one_hour_ago": "1時間前",
                "hours_ago": "{hours}時間前",
                "one_day_ago": "1日前",
                "days_ago": "{days}日前"
            }
        })
    }

    fn spanish_translations() -> Value {
        json!({
            "app": {
                "title": "Claude Code",
                "description": "Entorno de desarrollo impulsado por IA"
            },
            "menu": {
                "file": "Archivo",
                "edit": "Editar",
                "view": "Ver",
                "help": "Ayuda",
                "settings": "Configuración",
                "language": "Idioma"
            },
            "dialog": {
                "confirm": "Confirmar",
                "cancel": "Cancelar",
                "ok": "Aceptar",
                "yes": "Sí",
                "no": "No",
                "close": "Cerrar"
            },
            "messages": {
                "welcome": "Bienvenido a Claude Code",
                "loading": "Cargando...",
                "error": "Error",
                "success": "Éxito",
                "warning": "Advertencia",
                "info": "Información"
            },
            "auth": {
                "login": "Iniciar sesión",
                "logout": "Cerrar sesión",
                "signin": "Registrarse",
                "signout": "Cerrar sesión",
                "password": "Contraseña",
                "email": "Correo electrónico",
                "remember_me": "Recuérdame"
            },
            "session": {
                "new_session": "Nueva sesión",
                "open_session": "Abrir sesión",
                "close_session": "Cerrar sesión",
                "save_session": "Guardar sesión",
                "unsaved_changes": "Tienes cambios sin guardar"
            },
            "time": {
                "just_now": "Justo ahora",
                "one_minute_ago": "Hace 1 minuto",
                "minutes_ago": "Hace {minutes} minutos",
                "one_hour_ago": "Hace 1 hora",
                "hours_ago": "Hace {hours} horas",
                "one_day_ago": "Hace 1 día",
                "days_ago": "Hace {days} días"
            }
        })
    }
}

impl Default for TranslationLoader {
    fn default() -> Self {
        Self::new().unwrap_or_else(|_| Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_translations_loaded() {
        let loader = TranslationLoader::new();
        assert!(loader.is_ok());
    }

    #[test]
    fn test_get_english_translation() {
        let loader = TranslationLoader::new().unwrap();
        let title = loader.get(Locale::English, "app.title");
        assert_eq!(title, Some("Claude Code".to_string()));
    }

    #[test]
    fn test_get_chinese_translation() {
        let loader = TranslationLoader::new().unwrap();
        let title = loader.get(Locale::ChineseSimplified, "app.title");
        assert_eq!(title, Some("Claude Code".to_string()));
    }

    #[test]
    fn test_missing_translation_returns_none() {
        let loader = TranslationLoader::new().unwrap();
        let missing = loader.get(Locale::English, "nonexistent.key");
        assert!(missing.is_none());
    }
}
