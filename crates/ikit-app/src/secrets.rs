//! Secret storage. Orgs keep their secrets in their encrypted file ([`crate::AgeFileStore`]);
//! [`KeyringStore`] only reads (and then deletes) what older versions left in the OS keychain.
//! Tests use [`MemorySecretStore`].

use std::collections::HashMap;
use std::sync::Mutex;

/// Keychain service name all ikit entries are filed under.
pub const KEYRING_SERVICE: &str = "ikit";

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError>;
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError>;
    /// Deleting a missing key is not an error.
    fn delete(&self, key: &str) -> Result<(), SecretError>;
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SecretError(String);

impl SecretError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

fn keychain_error(e: keyring::Error) -> SecretError {
    SecretError(format!("keychain error: {e}"))
}

/// Whether `e` says this machine has no keychain at all (a home without one, a server with
/// no secret service): then there's nothing an older version could have left in it. A locked
/// or refused keychain is still an error.
fn no_keychain(e: &keyring::Error) -> bool {
    let text = e.to_string();
    matches!(e, keyring::Error::PlatformFailure(_))
        && (text.contains("default keychain could not be found")
            || text.contains("org.freedesktop.secrets was not provided")
            || text.contains("ServiceUnknown"))
}

/// Stores each secret as a generic password under [`KEYRING_SERVICE`], with `key` as the account.
#[derive(Debug, Default)]
pub struct KeyringStore;

impl KeyringStore {
    fn entry(key: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(KEYRING_SERVICE, key).map_err(keychain_error)
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        match Self::entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) if no_keychain(&e) => Ok(None),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        Self::entry(key)?
            .set_password(value)
            .map_err(keychain_error)
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) if no_keychain(&e) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }
}

#[derive(Debug, Default)]
pub struct MemorySecretStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.0
            .lock()
            .unwrap()
            .insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}
