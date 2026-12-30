const MAX_PASSWORD_BYTES: usize = 4096;

pub(super) fn valid_identity(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

pub(super) fn valid_identity_opt(value: Option<&str>) -> bool {
    value.is_none_or(valid_identity)
}

pub(super) fn valid_password(password: &str) -> bool {
    !password.is_empty() && password.len() <= MAX_PASSWORD_BYTES && !password.contains('\0')
}
