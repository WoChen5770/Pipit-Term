use pipit_core::{CoreError, CoreResult, TotpConfig};
use totp_rs::{Algorithm, Secret, TOTP};

/// Generate the current RFC 6238 TOTP code from a `TotpConfig` (`otpauth://` URI or Base32 secret).
pub fn generate_totp_code(cfg: &TotpConfig) -> CoreResult<String> {
    let raw = cfg.secret.expose().trim();
    let totp = if raw.starts_with("otpauth://") {
        TOTP::from_url(raw)
            .map_err(|e| CoreError::Transport(format!("invalid otpauth URI: {e}")))?
    } else {
        let cleaned: String = raw
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();
        let secret = Secret::Encoded(cleaned)
            .to_bytes()
            .map_err(|e| CoreError::Transport(format!("invalid Base32 TOTP secret: {e}")))?;
        if secret.is_empty() {
            return Err(CoreError::Transport(
                "invalid Base32 TOTP secret: empty secret".to_string(),
            ));
        }
        TOTP::new_unchecked(
            Algorithm::SHA1,
            cfg.digits.clamp(6, 8),
            1,
            cfg.step_secs.max(15),
            secret,
            Some("Pipit Term".to_string()),
            "ssh".to_string(),
        )
    };

    totp.generate_current()
        .map_err(|e| CoreError::Transport(format!("TOTP generation failed: {e}")))
}

#[cfg(test)]
mod tests {
    use pipit_core::SecretText;

    use super::*;

    #[test]
    fn generates_6_digit_totp_code_from_base32_secret() {
        let cfg = TotpConfig {
            secret: SecretText::new("JBSWY3DPEHPK3PXP"),
            digits: 6,
            step_secs: 30,
        };
        let code = generate_totp_code(&cfg).unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }
}
