//! Accounts: registration, sign-in, profile, email and password changes.

use std::collections::HashSet;
use std::sync::OnceLock;

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use drawcraft_sync_protocol::{
    AuthResponse, CheckEmailResponse, MAX_PASSWORD_LEN, UserProfile, derive_username_from_email,
    normalize_email, normalize_username, now_unix_ms, sanitize_device_name, sanitize_display_name,
    validate_password,
};
use redb::{ReadableDatabase, ReadableTable, Table};
use uuid::Uuid;

use super::schema::{
    ACCESS_TOKENS, REFRESH_TOKENS, TRASHED_USERS, USER_CURSORS, USERS, USERS_BY_EMAIL,
    USERS_BY_NAME,
};
use super::tokens::{TokenTables, issue_tokens, prune_user_tokens, revoke_user_tokens};
use super::trash::{TrashedUserRow, live_trashed_users};
use super::{DbError, ServerDb, TokenTtls, UserRow, from_json, to_json};

/// Argon2id with explicit OWASP parameters (19 MiB, 2 passes, 1 lane).
fn argon2() -> Argon2<'static> {
    let params = Params::new(19 * 1024, 2, 1, None).unwrap_or_default();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub(crate) fn hash_password(password: &str) -> Result<String, DbError> {
    argon2()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| DbError::Storage(format!("password hashing failed: {e}")))
}

pub(crate) fn verify_password(password: &str, phc_hash: &str) -> bool {
    PasswordHash::new(phc_hash).is_ok_and(|parsed| {
        argon2()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// Spends the same Argon2 work as a real check so unknown accounts are not faster to reject.
fn equalize_password_timing(password: &str) {
    static DUMMY: OnceLock<Option<String>> = OnceLock::new();
    if let Some(hash) = DUMMY.get_or_init(|| hash_password("drawcraft-timing-equalizer").ok()) {
        let _ = verify_password(password, hash);
    }
}

/// A user's account in either the active table or the server Trash.
enum AccountMatch {
    Active(UserRow),
    Trashed(TrashedUserRow),
    Missing,
}

/// Normalized sign-in identifier (lowercase).
pub(crate) enum Identifier {
    Email(String),
    Username(String),
}

impl Identifier {
    /// Email wins when present; a username containing `@` is treated as an email.
    pub(crate) fn parse(email: Option<&str>, username: &str) -> Result<Self, DbError> {
        let invalid = || DbError::Validation("Enter your email address or username.".to_string());
        if let Some(raw) = email.map(str::trim).filter(|s| !s.is_empty()) {
            return normalize_email(raw)
                .map(|(_, lower)| Self::Email(lower))
                .map_err(|_| invalid());
        }
        let raw = username.trim();
        if raw.contains('@') {
            return normalize_email(raw)
                .map(|(_, lower)| Self::Email(lower))
                .map_err(|_| invalid());
        }
        normalize_username(raw)
            .map(|(_, lower)| Self::Username(lower))
            .map_err(|_| invalid())
    }

    /// Accepts a user id, an email or a username (admin commands).
    pub(crate) fn matches(&self, user: &UserRow) -> bool {
        match self {
            Self::Email(lower) => user.email_lower.as_deref() == Some(lower.as_str()),
            Self::Username(lower) => user.username_lower == *lower,
        }
    }
}

pub struct Registration<'a> {
    pub email: Option<&'a str>,
    pub username: &'a str,
    pub password: &'a str,
    pub display_name: Option<&'a str>,
    pub device_name: Option<&'a str>,
}

pub struct Credentials<'a> {
    pub email: Option<&'a str>,
    pub username: &'a str,
    pub password: &'a str,
    pub device_name: Option<&'a str>,
}

pub struct ResetCompletion<'a> {
    pub email: Option<&'a str>,
    pub username: &'a str,
    pub recovery_code: &'a str,
    pub new_password: &'a str,
    pub device_name: Option<&'a str>,
}

/// Normalized registration input, validated before the write transaction.
struct NewAccount {
    email: Option<(String, String)>,
    base_username: String,
    strict_username: bool,
    display_name: String,
    device_name: String,
    password_hash: String,
}

fn prepare_registration(reg: &Registration<'_>) -> Result<NewAccount, DbError> {
    let email = match reg.email.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(normalize_email(raw)?),
        None if reg.username.contains('@') => Some(normalize_email(reg.username)?),
        None => None,
    };
    let explicit = reg.username.trim();
    let (base_username, strict_username) = match (&email, explicit) {
        (Some((display, _)), raw) if raw.is_empty() || raw.contains('@') => {
            (derive_username_from_email(display), false)
        }
        (_, raw) => (normalize_username(raw)?.0, true),
    };
    validate_password(reg.password)?;
    let fallback = email
        .as_ref()
        .map_or(base_username.as_str(), |(display, _)| display.as_str());
    Ok(NewAccount {
        display_name: sanitize_display_name(reg.display_name.unwrap_or(""), fallback),
        device_name: sanitize_device_name(reg.device_name.unwrap_or("")),
        password_hash: hash_password(reg.password)?,
        email,
        base_username,
        strict_username,
    })
}

type StrTable<'t> = Table<'t, &'static str, &'static str>;

fn ensure_email_free(
    by_email: &StrTable<'_>,
    trashed: &[TrashedUserRow],
    email: &(String, String),
) -> Result<(), DbError> {
    let (display, lower) = email;
    if by_email.get(lower.as_str())?.is_some() {
        return Err(DbError::EmailTaken(display.clone()));
    }
    if trashed
        .iter()
        .any(|t| t.user.email_lower.as_deref() == Some(lower.as_str()))
    {
        return Err(DbError::EmailInTrash(display.clone()));
    }
    Ok(())
}

fn allocate_unique_username(
    by_name: &StrTable<'_>,
    trashed_names: &HashSet<String>,
    account: &NewAccount,
    user_id: &str,
) -> Result<(String, String), DbError> {
    let base = account.base_username.as_str();
    let base_lower = base.to_ascii_lowercase();
    let active_taken = by_name.get(base_lower.as_str())?.is_some();
    let trashed_taken = trashed_names.contains(&base_lower);
    if !active_taken && !trashed_taken {
        return Ok((base.to_string(), base_lower));
    }
    if account.strict_username {
        return Err(if active_taken {
            DbError::UsernameTaken(base.to_string())
        } else {
            DbError::UsernameInTrash(base.to_string())
        });
    }
    let stem: String = base.chars().take(26).collect();
    for suffix in 2..=99 {
        let cand = format!("{stem}_{suffix}");
        let lower = cand.to_ascii_lowercase();
        if by_name.get(lower.as_str())?.is_none() && !trashed_names.contains(&lower) {
            return Ok((cand, lower));
        }
    }
    let short: String = user_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(6)
        .collect();
    let stem: String = base.chars().take(24).collect();
    let cand = format!("{stem}_{short}");
    let lower = cand.to_ascii_lowercase();
    Ok((cand, lower))
}

fn lookup_active(
    rx: &redb::ReadTransaction,
    ident: &Identifier,
) -> Result<Option<UserRow>, DbError> {
    let (index, key) = match ident {
        Identifier::Email(lower) => (rx.open_table(USERS_BY_EMAIL)?, lower.as_str()),
        Identifier::Username(lower) => (rx.open_table(USERS_BY_NAME)?, lower.as_str()),
    };
    let Some(user_id) = index.get(key)?.map(|g| g.value().to_string()) else {
        return Ok(None);
    };
    let users = rx.open_table(USERS)?;
    users
        .get(user_id.as_str())?
        .map(|g| from_json(g.value()))
        .transpose()
}

impl ServerDb {
    fn find_account(&self, ident: &Identifier) -> Result<AccountMatch, DbError> {
        let rx = self.db.begin_read()?;
        if let Some(row) = lookup_active(&rx, ident)? {
            return Ok(AccountMatch::Active(row));
        }
        let trashed = rx.open_table(TRASHED_USERS)?;
        for item in trashed.iter()? {
            let (_, v) = item?;
            let row: TrashedUserRow = from_json(v.value())?;
            if ident.matches(&row.user) {
                return Ok(AccountMatch::Trashed(row));
            }
        }
        Ok(AccountMatch::Missing)
    }

    fn issue_session(
        &self,
        user: &UserRow,
        device_name: &str,
        revoke_others: bool,
        ttls: TokenTtls,
    ) -> Result<AuthResponse, DbError> {
        let now = now_unix_ms();
        let tx = self.db.begin_write()?;
        let auth = {
            let mut access = tx.open_table(ACCESS_TOKENS)?;
            let mut refresh = tx.open_table(REFRESH_TOKENS)?;
            let mut tables = TokenTables {
                access: &mut access,
                refresh: &mut refresh,
            };
            if revoke_others {
                revoke_user_tokens(&mut tables, &user.user_id, None)?;
            } else {
                prune_user_tokens(&mut tables, &user.user_id, now)?;
            }
            issue_tokens(user, device_name, None, ttls, &mut tables)?
        };
        tx.commit()?;
        Ok(auth)
    }

    /// Creates an account and signs it in.
    pub fn register_user(
        &self,
        reg: &Registration<'_>,
        registration_open: bool,
        ttls: TokenTtls,
    ) -> Result<AuthResponse, DbError> {
        if !registration_open {
            return Err(DbError::RegistrationClosed);
        }
        let account = prepare_registration(reg)?;
        let now = now_unix_ms();
        self.cleanup_expired_trashed_users()?;
        let user_id = Uuid::new_v4().to_string();

        let tx = self.db.begin_write()?;
        let auth = {
            let trashed = live_trashed_users(&tx.open_table(TRASHED_USERS)?, now)?;
            let mut by_email = tx.open_table(USERS_BY_EMAIL)?;
            if let Some(email) = &account.email {
                ensure_email_free(&by_email, &trashed, email)?;
            }
            let trashed_names: HashSet<String> =
                trashed.into_iter().map(|t| t.user.username_lower).collect();
            let mut by_name = tx.open_table(USERS_BY_NAME)?;
            let (username, username_lower) =
                allocate_unique_username(&by_name, &trashed_names, &account, &user_id)?;
            let user = UserRow {
                user_id: user_id.clone(),
                email: account.email.as_ref().map(|(d, _)| d.clone()),
                email_lower: account.email.as_ref().map(|(_, l)| l.clone()),
                username,
                username_lower,
                display_name: account.display_name,
                password_hash: account.password_hash,
                created_at_ms: now,
                updated_at_ms: now,
                must_change_password: false,
            };
            tx.open_table(USERS)?
                .insert(user_id.as_str(), to_json(&user)?.as_str())?;
            by_name.insert(user.username_lower.as_str(), user_id.as_str())?;
            if let Some(lower) = &user.email_lower {
                by_email.insert(lower.as_str(), user_id.as_str())?;
            }
            tx.open_table(USER_CURSORS)?
                .insert(user_id.as_str(), 0u64)?;
            let mut access = tx.open_table(ACCESS_TOKENS)?;
            let mut refresh = tx.open_table(REFRESH_TOKENS)?;
            let mut tables = TokenTables {
                access: &mut access,
                refresh: &mut refresh,
            };
            issue_tokens(&user, &account.device_name, None, ttls, &mut tables)?
        };
        tx.commit()?;
        Ok(auth)
    }

    /// Signs in with email or username. Every failure that could reveal whether an account
    /// exists maps to [`DbError::InvalidCredentials`].
    pub fn login_user(
        &self,
        creds: &Credentials<'_>,
        ttls: TokenTtls,
    ) -> Result<AuthResponse, DbError> {
        let ident = Identifier::parse(creds.email, creds.username)
            .map_err(|_| DbError::InvalidCredentials)?;
        if creds.password.is_empty() || creds.password.len() > MAX_PASSWORD_LEN {
            return Err(DbError::InvalidCredentials);
        }
        let user = match self.find_account(&ident)? {
            AccountMatch::Active(user) => user,
            AccountMatch::Trashed(row) => {
                let now = now_unix_ms();
                if !row.is_expired(now) && password_matches(&row.user, creds.password) {
                    return Err(DbError::AccountInTrash);
                }
                return Err(DbError::InvalidCredentials);
            }
            AccountMatch::Missing => {
                equalize_password_timing(creds.password);
                return Err(DbError::InvalidCredentials);
            }
        };
        if user.must_change_password {
            return Err(if password_matches(&user, creds.password) {
                DbError::PasswordChangeRequired
            } else {
                DbError::PasswordResetRequired
            });
        }
        if !verify_password(creds.password, &user.password_hash) {
            return Err(DbError::InvalidCredentials);
        }
        let device = sanitize_device_name(creds.device_name.unwrap_or(""));
        self.issue_session(&user, &device, false, ttls)
    }

    pub fn check_email_exists(
        &self,
        email_raw: &str,
        registration_open: bool,
    ) -> Result<CheckEmailResponse, DbError> {
        let (_, lower) = normalize_email(email_raw)?;
        let exists = !matches!(
            self.find_account(&Identifier::Email(lower))?,
            AccountMatch::Missing
        );
        Ok(CheckEmailResponse {
            exists,
            registration_open,
        })
    }

    pub fn change_email(
        &self,
        user_id: &str,
        current_password: &str,
        new_email_raw: &str,
    ) -> Result<UserProfile, DbError> {
        let (new_email, new_lower) = normalize_email(new_email_raw)?;
        let now = now_unix_ms();
        let user = self.require_user(user_id)?;
        if !verify_password(current_password, &user.password_hash) {
            return Err(DbError::IncorrectCurrentPassword);
        }
        if user.email_lower.as_deref() == Some(new_lower.as_str()) {
            return Ok(user.to_profile());
        }
        let tx = self.db.begin_write()?;
        let profile = {
            let trashed = live_trashed_users(&tx.open_table(TRASHED_USERS)?, now)?;
            let mut by_email = tx.open_table(USERS_BY_EMAIL)?;
            ensure_email_free(&by_email, &trashed, &(new_email.clone(), new_lower.clone()))?;
            let mut users = tx.open_table(USERS)?;
            let mut row = load_user(&users, user_id)?;
            if let Some(old) = row.email_lower.take() {
                by_email.remove(old.as_str())?;
            }
            by_email.insert(new_lower.as_str(), user_id)?;
            row.email = Some(new_email);
            row.email_lower = Some(new_lower);
            row.updated_at_ms = now;
            users.insert(user_id, to_json(&row)?.as_str())?;
            row.to_profile()
        };
        tx.commit()?;
        Ok(profile)
    }

    pub fn update_profile(
        &self,
        user_id: &str,
        new_username_raw: Option<&str>,
        new_display_name_raw: Option<&str>,
    ) -> Result<UserProfile, DbError> {
        if new_username_raw.is_none() && new_display_name_raw.is_none() {
            return Err(DbError::Validation(
                "No profile changes were provided.".to_string(),
            ));
        }
        let parsed_username = new_username_raw.map(normalize_username).transpose()?;
        let now = now_unix_ms();
        let tx = self.db.begin_write()?;
        let profile = {
            let trashed = live_trashed_users(&tx.open_table(TRASHED_USERS)?, now)?;
            let mut users = tx.open_table(USERS)?;
            let mut by_name = tx.open_table(USERS_BY_NAME)?;
            let mut row = load_user(&users, user_id)?;
            if let Some((clean, lower)) = parsed_username {
                if lower != row.username_lower {
                    if by_name.get(lower.as_str())?.is_some() {
                        return Err(DbError::UsernameTaken(clean));
                    }
                    if trashed.iter().any(|t| t.user.username_lower == lower) {
                        return Err(DbError::UsernameInTrash(clean));
                    }
                    by_name.remove(row.username_lower.as_str())?;
                    by_name.insert(lower.as_str(), user_id)?;
                }
                row.username = clean;
                row.username_lower = lower;
            }
            if let Some(raw) = new_display_name_raw {
                row.display_name = sanitize_display_name(raw, &row.username);
            }
            row.updated_at_ms = now;
            users.insert(user_id, to_json(&row)?.as_str())?;
            row.to_profile()
        };
        tx.commit()?;
        Ok(profile)
    }

    /// Changes the password and signs out every other sign-in (`keep_family` stays valid).
    pub fn change_password(
        &self,
        user_id: &str,
        keep_family: &str,
        current_password: &str,
        new_password: &str,
    ) -> Result<UserProfile, DbError> {
        validate_password(new_password)?;
        if current_password.is_empty() || current_password.len() > MAX_PASSWORD_LEN {
            return Err(DbError::IncorrectCurrentPassword);
        }
        let user = self.require_user(user_id)?;
        if !verify_password(current_password, &user.password_hash) {
            return Err(DbError::IncorrectCurrentPassword);
        }
        if new_password == current_password {
            return Err(DbError::Validation(
                "New password must be different from your current password.".to_string(),
            ));
        }
        let new_hash = hash_password(new_password)?;
        let tx = self.db.begin_write()?;
        let profile = {
            let mut users = tx.open_table(USERS)?;
            let mut row = load_user(&users, user_id)?;
            row.password_hash = new_hash;
            row.must_change_password = false;
            row.updated_at_ms = now_unix_ms();
            users.insert(user_id, to_json(&row)?.as_str())?;
            let mut access = tx.open_table(ACCESS_TOKENS)?;
            let mut refresh = tx.open_table(REFRESH_TOKENS)?;
            let mut tables = TokenTables {
                access: &mut access,
                refresh: &mut refresh,
            };
            revoke_user_tokens(&mut tables, user_id, Some(keep_family))?;
            row.to_profile()
        };
        tx.commit()?;
        Ok(profile)
    }

    /// Finishes an administrator-initiated reset: the temporary code becomes a new password.
    pub fn complete_password_reset(
        &self,
        req: &ResetCompletion<'_>,
        ttls: TokenTtls,
    ) -> Result<AuthResponse, DbError> {
        let ident = Identifier::parse(req.email, req.username)?;
        validate_password(req.new_password)?;
        let code = req.recovery_code.trim();
        if code.is_empty() || code.len() > MAX_PASSWORD_LEN {
            return Err(DbError::Validation(
                "Enter the temporary recovery code generated on the server.".to_string(),
            ));
        }
        let mut user = match self.find_account(&ident)? {
            AccountMatch::Active(user) => user,
            AccountMatch::Trashed(row) => {
                if !row.is_expired(now_unix_ms()) && verify_password(code, &row.user.password_hash)
                {
                    return Err(DbError::AccountInTrash);
                }
                return Err(DbError::InvalidCredentials);
            }
            AccountMatch::Missing => {
                equalize_password_timing(code);
                return Err(DbError::InvalidCredentials);
            }
        };
        if !user.must_change_password {
            return Err(DbError::Validation(
                "This account has no pending password reset. Sign in with your regular password."
                    .to_string(),
            ));
        }
        if !verify_password(code, &user.password_hash) {
            return Err(DbError::Validation(
                "Invalid recovery code. Check the code generated on the server and try again."
                    .to_string(),
            ));
        }
        if req.new_password == code {
            return Err(DbError::Validation(
                "New password must be different from the temporary recovery code.".to_string(),
            ));
        }
        user.password_hash = hash_password(req.new_password)?;
        user.must_change_password = false;
        user.updated_at_ms = now_unix_ms();
        self.store_user(&user)?;
        let device = sanitize_device_name(req.device_name.unwrap_or(""));
        self.issue_session(&user, &device, true, ttls)
    }

    pub(crate) fn require_user(&self, user_id: &str) -> Result<UserRow, DbError> {
        let rx = self.db.begin_read()?;
        let users = rx.open_table(USERS)?;
        load_user(&users, user_id)
    }

    fn store_user(&self, user: &UserRow) -> Result<(), DbError> {
        let tx = self.db.begin_write()?;
        tx.open_table(USERS)?
            .insert(user.user_id.as_str(), to_json(user)?.as_str())?;
        tx.commit()?;
        Ok(())
    }
}

fn load_user(
    users: &impl ReadableTable<&'static str, &'static str>,
    user_id: &str,
) -> Result<UserRow, DbError> {
    match users.get(user_id)? {
        Some(guard) => from_json(guard.value()),
        None => Err(DbError::Unauthorized),
    }
}

/// Password check that also accepts a temporary code typed with surrounding spaces.
fn password_matches(user: &UserRow, password: &str) -> bool {
    if verify_password(password, &user.password_hash) {
        return true;
    }
    let trimmed = password.trim();
    user.must_change_password
        && !trimmed.is_empty()
        && trimmed != password
        && verify_password(trimmed, &user.password_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::{TTLS, temp_db};

    fn reg<'a>(email: Option<&'a str>, username: &'a str) -> Registration<'a> {
        Registration {
            email,
            username,
            password: "correct horse battery",
            display_name: None,
            device_name: Some("Desk"),
        }
    }

    fn creds<'a>(email: Option<&'a str>, username: &'a str, password: &'a str) -> Credentials<'a> {
        Credentials {
            email,
            username,
            password,
            device_name: None,
        }
    }

    #[test]
    fn register_then_login_by_email_and_username() {
        let t = temp_db("users_login");
        let auth =
            t.db.register_user(&reg(Some("Ada@Example.org"), "ada"), true, TTLS)
                .unwrap();
        assert_eq!(auth.user.username, "ada");
        assert!(
            t.db.login_user(
                &creds(Some("ada@example.org"), "", "correct horse battery"),
                TTLS
            )
            .is_ok()
        );
        assert!(
            t.db.login_user(&creds(None, "ADA", "correct horse battery"), TTLS)
                .is_ok()
        );
    }

    #[test]
    fn login_failures_are_uniform() {
        let t = temp_db("users_uniform");
        t.db.register_user(&reg(Some("ada@example.org"), ""), true, TTLS)
            .unwrap();
        let wrong_pw =
            t.db.login_user(&creds(Some("ada@example.org"), "", "wrong password!"), TTLS);
        let unknown = t.db.login_user(
            &creds(Some("nobody@example.org"), "", "wrong password!"),
            TTLS,
        );
        let bad_ident = t.db.login_user(&creds(None, "!", "wrong password!"), TTLS);
        for res in [wrong_pw, unknown, bad_ident] {
            assert!(matches!(res, Err(DbError::InvalidCredentials)));
        }
    }

    #[test]
    fn duplicates_and_closed_registration_are_rejected() {
        let t = temp_db("users_dup");
        t.db.register_user(&reg(Some("ada@example.org"), "ada"), true, TTLS)
            .unwrap();
        assert!(matches!(
            t.db.register_user(&reg(Some("ADA@example.org"), "other"), true, TTLS),
            Err(DbError::EmailTaken(_))
        ));
        assert!(matches!(
            t.db.register_user(&reg(Some("b@example.org"), "Ada"), true, TTLS),
            Err(DbError::UsernameTaken(_))
        ));
        // Derived usernames get a suffix instead of failing.
        let derived =
            t.db.register_user(&reg(Some("ada@other.example"), ""), true, TTLS)
                .unwrap();
        assert_eq!(derived.user.username, "ada_2");
        assert!(matches!(
            t.db.register_user(&reg(Some("c@example.org"), ""), false, TTLS),
            Err(DbError::RegistrationClosed)
        ));
    }

    #[test]
    fn password_change_keeps_current_sign_in_only() {
        let t = temp_db("users_pw");
        let a =
            t.db.register_user(&reg(Some("ada@example.org"), ""), true, TTLS)
                .unwrap();
        let b =
            t.db.login_user(
                &creds(Some("ada@example.org"), "", "correct horse battery"),
                TTLS,
            )
            .unwrap();
        let session = t.db.authenticate_access_token(&a.access_token).unwrap();
        t.db.change_password(
            &a.user.user_id,
            &session.family_id,
            "correct horse battery",
            "a brand new password",
        )
        .unwrap();
        assert!(t.db.authenticate_access_token(&a.access_token).is_ok());
        assert!(t.db.authenticate_access_token(&b.access_token).is_err());
        assert!(matches!(
            t.db.login_user(
                &creds(Some("ada@example.org"), "", "correct horse battery"),
                TTLS
            ),
            Err(DbError::InvalidCredentials)
        ));
    }

    #[test]
    fn stored_hashes_are_argon2id_with_explicit_parameters() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert!(verify_password("correct horse battery", &hash));
        assert!(!verify_password("wrong", &hash));
        assert!(!verify_password("x", "not-a-phc-string"));
    }
}
