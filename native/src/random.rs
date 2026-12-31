//! Random bytes from the operating system, for secrets and names.

/// `N` bytes straight from the operating system's random source.
pub fn bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|e| format!("could not read random bytes: {e}"))?;
    Ok(bytes)
}

/// Random bytes as lowercase hex, for secrets.
pub fn hex<const N: usize>() -> Result<String, String> {
    Ok(bytes::<N>()?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
