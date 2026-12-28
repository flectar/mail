//! Link the passphrase entry points for the package cost trial. No files are
//! opened or saved. In particular no work factor calibration runs at startup.
use age::secrecy::SecretString;

fn write(passphrase: SecretString, input: &[u8]) -> Result<Vec<u8>, age::EncryptError> {
    let mut recipient = age::scrypt::Recipient::new(passphrase);
    recipient.set_work_factor(17);
    age::encrypt(&recipient, input)
}

fn read(passphrase: SecretString, input: &[u8]) -> Result<Vec<u8>, age::DecryptError> {
    use std::io::Read;

    let mut identity = age::scrypt::Identity::new(passphrase);
    identity.set_max_work_factor(18);
    let decryptor = age::Decryptor::new_buffered(input)?;
    if !decryptor.is_scrypt() {
        return Err(age::DecryptError::NoMatchingKeys);
    }
    let mut reader = decryptor.decrypt(std::iter::once(&identity as _))?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn retain_entry_points() {
    // Taking the pointers keeps the functions in both release binaries
    // after link-time optimization, without running either one.
    std::hint::black_box(write as fn(SecretString, &[u8]) -> Result<Vec<u8>, age::EncryptError>);
    std::hint::black_box(read as fn(SecretString, &[u8]) -> Result<Vec<u8>, age::DecryptError>);
}
