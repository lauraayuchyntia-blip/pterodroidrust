use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Admin,
    Reseller,
    Support,
    User,
}

impl Role {
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "owner" => Role::Owner,
            "admin" => Role::Admin,
            "reseller" => Role::Reseller,
            "support" | "moderator" | "mod" => Role::Support,
            _ => Role::User,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Reseller => "reseller",
            Role::Support => "support",
            Role::User => "user",
        }
    }

    pub fn level(&self) -> u8 {
        match self {
            Role::Owner => 100,
            Role::Admin => 80,
            Role::Reseller => 60,
            Role::Support => 40,
            Role::User => 10,
        }
    }

    pub fn can_manage_settings(&self) -> bool {
        matches!(self, Role::Owner)
    }

    pub fn can_manage_eggs(&self) -> bool {
        matches!(self, Role::Owner | Role::Admin)
    }

    pub fn can_manage_users(&self) -> bool {
        matches!(self, Role::Owner | Role::Admin | Role::Reseller)
    }

    pub fn can_create_server(&self) -> bool {
        matches!(self, Role::Owner | Role::Admin | Role::Reseller)
    }

    pub fn can_delete_server(&self) -> bool {
        matches!(self, Role::Owner | Role::Admin | Role::Reseller)
    }

    pub fn can_view_all_servers(&self) -> bool {
        matches!(self, Role::Owner | Role::Admin | Role::Support)
    }
}

pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let salt_hex = hex::encode(salt);
    let digest = stretch_hash(&salt_hex, password, 4096);
    format!("s256$4096${}${}", salt_hex, digest)
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "s256" {
        return false;
    }
    let rounds: u32 = match parts[1].parse() {
        Ok(r) => r,
        Err(_) => return false,
    };
    let expected = stretch_hash(parts[2], password, rounds);
    constant_time_eq(expected.as_bytes(), parts[3].as_bytes())
}

fn stretch_hash(salt_hex: &str, password: &str, rounds: u32) -> String {
    let mut buf = format!("{}:{}", salt_hex, password).into_bytes();
    for _ in 0..rounds {
        let mut hasher = Sha256::new();
        hasher.update(&buf);
        buf = hasher.finalize().to_vec();
    }
    hex::encode(buf)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn new_session_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}
