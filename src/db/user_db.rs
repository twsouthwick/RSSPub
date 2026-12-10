use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Serialize;

use super::LOCAL_USER_ID;

fn ts(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[derive(Debug, Clone)]
pub struct OidcIdentity {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    /// Groups/roles reported by the identity provider at sign-in.
    pub groups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    pub has_identity: bool,
    /// Groups from the user's most recent sign-in.
    pub groups: Vec<String>,
}

fn groups_json(groups: &[String]) -> String {
    serde_json::to_string(groups).unwrap_or_else(|_| "[]".to_string())
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ApiToken {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

pub struct PendingLogin {
    pub nonce: String,
    pub pkce_verifier: String,
    pub return_to: Option<String>,
}

/// Returns the user for an OIDC identity, creating it on first login. When the identity's
/// verified email matches `owner_email` and the local user has not been claimed yet, the
/// identity claims the local user and therefore all data that predates multi-user support.
pub fn upsert_oidc_user(
    conn: &Connection,
    identity: &OidcIdentity,
    owner_email: Option<&str>,
) -> Result<i64> {
    let now = ts(Utc::now());
    let groups = groups_json(&identity.groups);
    let tx = conn.unchecked_transaction()?;
    let existing = find_oidc_user(&tx, identity)?;

    let id = if let Some(id) = existing {
        tx.execute(
            "UPDATE users SET email = ?1, email_verified = ?2, name = ?3, groups = ?4, last_login_at = ?5 WHERE id = ?6",
            params![identity.email, identity.email_verified, identity.name, groups, now, id],
        )?;
        id
    } else {
        let is_owner = identity.email_verified
            && matches!(
                (identity.email.as_deref(), owner_email),
                (Some(email), Some(owner)) if email.trim().eq_ignore_ascii_case(owner.trim())
            );
        let claimed = is_owner
            && tx.execute(
                "UPDATE users SET issuer = ?1, subject = ?2, email = ?3, email_verified = ?4, name = ?5, groups = ?6, last_login_at = ?7
                 WHERE id = ?8 AND issuer IS NULL",
                params![
                    identity.issuer,
                    identity.subject,
                    identity.email,
                    identity.email_verified,
                    identity.name,
                    groups,
                    now,
                    LOCAL_USER_ID
                ],
            )? > 0;
        if claimed {
            LOCAL_USER_ID
        } else {
            tx.execute(
                "INSERT INTO users (issuer, subject, email, email_verified, name, groups, created_at, last_login_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    identity.issuer,
                    identity.subject,
                    identity.email,
                    identity.email_verified,
                    identity.name,
                    groups,
                    now
                ],
            )?;
            tx.last_insert_rowid()
        }
    };
    tx.commit()?;
    Ok(id)
}

fn find_oidc_user(conn: &Connection, identity: &OidcIdentity) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM users WHERE issuer = ?1 AND subject = ?2",
        params![identity.issuer, identity.subject],
        |row| row.get(0),
    )
    .optional()
}

/// Records the groups of an existing user who was denied sign-in and revokes their
/// sessions, so access removed at the identity provider also ends existing sessions.
pub fn revoke_denied_user(conn: &Connection, identity: &OidcIdentity) -> Result<()> {
    if let Some(id) = find_oidc_user(conn, identity)? {
        conn.execute(
            "UPDATE users SET groups = ?1 WHERE id = ?2",
            params![groups_json(&identity.groups), id],
        )?;
        conn.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
    }
    Ok(())
}

pub fn get_user(conn: &Connection, id: i64) -> Result<Option<User>> {
    conn.query_row(
        "SELECT id, email, email_verified, name, issuer IS NOT NULL, groups FROM users WHERE id = ?1",
        [id],
        |row| {
            let groups: String = row.get(5)?;
            Ok(User {
                id: row.get(0)?,
                email: row.get(1)?,
                email_verified: row.get(2)?,
                name: row.get(3)?,
                has_identity: row.get(4)?,
                groups: serde_json::from_str(&groups).unwrap_or_default(),
            })
        },
    )
    .optional()
}

pub fn list_user_ids(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT id FROM users ORDER BY id")?;
    let ids = stmt.query_map([], |row| row.get(0))?;
    ids.collect()
}

pub fn create_session(
    conn: &Connection,
    user_id: i64,
    token_hash: &str,
    expires_at: DateTime<Utc>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![token_hash, user_id, ts(Utc::now()), ts(expires_at)],
    )?;
    Ok(())
}

pub fn find_session_user(conn: &Connection, token_hash: &str) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT user_id FROM sessions WHERE token_hash = ?1 AND expires_at > ?2",
        params![token_hash, ts(Utc::now())],
        |row| row.get(0),
    )
    .optional()
}

pub fn delete_session(conn: &Connection, token_hash: &str) -> Result<()> {
    conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])?;
    Ok(())
}

pub fn delete_expired_auth_state(conn: &Connection, pending_max_age: Duration) -> Result<()> {
    let now = Utc::now();
    conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", [ts(now)])?;
    conn.execute(
        "DELETE FROM oidc_pending WHERE created_at <= ?1",
        [ts(now - pending_max_age)],
    )?;
    Ok(())
}

pub fn create_api_token(conn: &Connection, user_id: i64, name: &str, token_hash: &str) -> Result<ApiToken> {
    let created_at = ts(Utc::now());
    conn.execute(
        "INSERT INTO api_tokens (user_id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![user_id, name, token_hash, created_at],
    )?;
    Ok(ApiToken {
        id: conn.last_insert_rowid(),
        name: name.to_string(),
        created_at,
        last_used_at: None,
    })
}

pub fn list_api_tokens(conn: &Connection, user_id: i64) -> Result<Vec<ApiToken>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, created_at, last_used_at FROM api_tokens WHERE user_id = ?1 ORDER BY id",
    )?;
    let tokens = stmt.query_map([user_id], |row| {
        Ok(ApiToken {
            id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            last_used_at: row.get(3)?,
        })
    })?;
    tokens.collect()
}

/// Returns false when the token does not exist or belongs to another user.
pub fn delete_api_token(conn: &Connection, user_id: i64, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "DELETE FROM api_tokens WHERE id = ?1 AND user_id = ?2",
        params![id, user_id],
    )? > 0)
}

pub fn find_api_token_user(conn: &Connection, token_hash: &str) -> Result<Option<i64>> {
    let user_id = conn
        .query_row(
            "SELECT user_id FROM api_tokens WHERE token_hash = ?1",
            [token_hash],
            |row| row.get(0),
        )
        .optional()?;
    if user_id.is_some() {
        conn.execute(
            "UPDATE api_tokens SET last_used_at = ?1 WHERE token_hash = ?2",
            params![ts(Utc::now()), token_hash],
        )?;
    }
    Ok(user_id)
}

pub fn save_pending_login(
    conn: &Connection,
    state_hash: &str,
    nonce: &str,
    pkce_verifier: &str,
    return_to: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO oidc_pending (state_hash, nonce, pkce_verifier, return_to, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![state_hash, nonce, pkce_verifier, return_to, ts(Utc::now())],
    )?;
    Ok(())
}

/// Removes and returns a pending login if it is younger than `max_age`.
pub fn take_pending_login(
    conn: &Connection,
    state_hash: &str,
    max_age: Duration,
) -> Result<Option<PendingLogin>> {
    let pending = conn
        .query_row(
            "SELECT nonce, pkce_verifier, return_to FROM oidc_pending WHERE state_hash = ?1 AND created_at > ?2",
            params![state_hash, ts(Utc::now() - max_age)],
            |row| {
                Ok(PendingLogin {
                    nonce: row.get(0)?,
                    pkce_verifier: row.get(1)?,
                    return_to: row.get(2)?,
                })
            },
        )
        .optional()?;
    conn.execute("DELETE FROM oidc_pending WHERE state_hash = ?1", [state_hash])?;
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema_init;

    fn identity(subject: &str, email: &str, verified: bool) -> OidcIdentity {
        OidcIdentity {
            issuer: "https://idp.example.com".into(),
            subject: subject.into(),
            email: Some(email.into()),
            email_verified: verified,
            name: Some(subject.into()),
            groups: Vec::new(),
        }
    }

    #[test]
    fn groups_are_stored_and_denied_users_lose_sessions() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let mut member = identity("g", "g@example.com", true);
        member.groups = vec!["rsspub".into(), "admins".into()];
        let id = upsert_oidc_user(&conn, &member, None).unwrap();
        assert_eq!(get_user(&conn, id).unwrap().unwrap().groups, member.groups);

        create_session(&conn, id, "s", Utc::now() + Duration::hours(1)).unwrap();
        member.groups.clear();
        revoke_denied_user(&conn, &member).unwrap();
        assert!(get_user(&conn, id).unwrap().unwrap().groups.is_empty());
        assert_eq!(find_session_user(&conn, "s").unwrap(), None);

        // Unknown identities are not created when denied.
        revoke_denied_user(&conn, &identity("new", "n@example.com", true)).unwrap();
        assert_eq!(list_user_ids(&conn).unwrap(), vec![LOCAL_USER_ID, id]);
    }

    #[test]
    fn owner_claims_local_user_once_and_others_get_new_accounts() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let owner = Some("Owner@Example.com");

        // An unverified email can't claim existing data.
        let unverified = upsert_oidc_user(&conn, &identity("a", "owner@example.com", false), owner).unwrap();
        assert_ne!(unverified, LOCAL_USER_ID);

        let claimed = upsert_oidc_user(&conn, &identity("b", "owner@example.com", true), owner).unwrap();
        assert_eq!(claimed, LOCAL_USER_ID);
        assert!(get_user(&conn, LOCAL_USER_ID).unwrap().unwrap().has_identity);

        // Logging in again returns the same account; a second matching identity can't claim it.
        assert_eq!(upsert_oidc_user(&conn, &identity("b", "owner@example.com", true), owner).unwrap(), LOCAL_USER_ID);
        let other = upsert_oidc_user(&conn, &identity("c", "owner@example.com", true), owner).unwrap();
        assert!(![LOCAL_USER_ID, unverified].contains(&other));

        let no_owner = upsert_oidc_user(&conn, &identity("d", "d@example.com", true), None).unwrap();
        assert!(![LOCAL_USER_ID, unverified, other].contains(&no_owner));
    }

    #[test]
    fn sessions_tokens_and_pending_logins() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other = upsert_oidc_user(&conn, &identity("x", "x@example.com", true), None).unwrap();

        create_session(&conn, other, "live", Utc::now() + Duration::hours(1)).unwrap();
        create_session(&conn, other, "expired", Utc::now() - Duration::hours(1)).unwrap();
        assert_eq!(find_session_user(&conn, "live").unwrap(), Some(other));
        assert_eq!(find_session_user(&conn, "expired").unwrap(), None);
        delete_session(&conn, "live").unwrap();
        assert_eq!(find_session_user(&conn, "live").unwrap(), None);

        let token = create_api_token(&conn, other, "kobo", "hash").unwrap();
        assert_eq!(find_api_token_user(&conn, "hash").unwrap(), Some(other));
        assert!(list_api_tokens(&conn, other).unwrap()[0].last_used_at.is_some());
        assert!(list_api_tokens(&conn, LOCAL_USER_ID).unwrap().is_empty());
        assert!(!delete_api_token(&conn, LOCAL_USER_ID, token.id).unwrap());
        assert!(delete_api_token(&conn, other, token.id).unwrap());
        assert_eq!(find_api_token_user(&conn, "hash").unwrap(), None);

        save_pending_login(&conn, "state", "nonce", "verifier", Some("/")).unwrap();
        let pending = take_pending_login(&conn, "state", Duration::minutes(10)).unwrap().unwrap();
        assert_eq!((pending.nonce.as_str(), pending.pkce_verifier.as_str()), ("nonce", "verifier"));
        assert!(take_pending_login(&conn, "state", Duration::minutes(10)).unwrap().is_none());

        save_pending_login(&conn, "old", "n", "v", None).unwrap();
        assert!(take_pending_login(&conn, "old", Duration::seconds(-1)).unwrap().is_none());
    }
}
