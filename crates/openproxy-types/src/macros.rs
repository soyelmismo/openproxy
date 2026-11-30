//! Declarative macros for type implementations.

/// Implements parsing (`parse`), formatting (`Display`), conversion (`FromStr`),
/// and string representation (`as_str`) for string-backed enums.
#[macro_export]
macro_rules! impl_string_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $variant:ident => $str:literal $(| $alias:literal)*
            ),* $(,)?
        }
        error: $err_label:literal
    ) => {
        $crate::impl_string_enum! {
            @impl
            meta: [$(#[$meta])*],
            vis: $vis,
            name: $name,
            variants: [
                $(
                    [$(#[$var_meta])*] $variant => $str $(| $alias)*
                ),*
            ],
            err_type: std::string::String,
            err_map: (|s: &str| format!("invalid {}: {s}", $err_label)),
            from_str_res: std::result::Result<$name, std::string::String>
        }
    };
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $variant:ident => $str:literal $(| $alias:literal)*
            ),* $(,)?
        }
        core_error: $err_label:literal
    ) => {
        $crate::impl_string_enum! {
            @impl
            meta: [$(#[$meta])*],
            vis: $vis,
            name: $name,
            variants: [
                $(
                    [$(#[$var_meta])*] $variant => $str $(| $alias)*
                ),*
            ],
            err_type: $crate::error::CoreError,
            err_map: (|s: &str| $crate::error::CoreError::Validation(format!("invalid {}: {s}", $err_label))),
            from_str_res: $crate::error::Result<$name>
        }
    };
    (
        @impl
        meta: [$(#[$meta:meta])*],
        vis: $vis:vis,
        name: $name:ident,
        variants: [
            $(
                [$(#[$var_meta:meta])*] $variant:ident => $str:literal $(| $alias:literal)*
            ),* $(,)?
        ],
        err_type: $err_ty:ty,
        err_map: ($err_fn:expr),
        from_str_res: $res_ty:ty
    ) => {
        $(#[$meta])*
        $vis enum $name {
            $(
                $(#[$var_meta])*
                $variant,
            )*
        }

        impl $name {
            #[inline]
            pub const fn as_str(&self) -> &'static str {
                match self {
                    $(
                        Self::$variant => $str,
                    )*
                }
            }

            pub fn parse(s: &str) -> $res_ty {
                match s {
                    $(
                        $str $(| $alias)* => Ok(Self::$variant),
                    )*
                    other => Err(($err_fn)(other)),
                }
            }

            #[inline]
            #[allow(dead_code)]
            pub fn from_db_opt(s: Option<&str>) -> Option<Self> {
                s.and_then(|v| Self::parse(v).ok())
            }
        }

        impl std::fmt::Display for $name {
            #[inline]
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = $err_ty;

            #[inline]
            fn from_str(s: &str) -> $res_ty {
                Self::parse(s)
            }
        }
    };
}

/// Trait for decoding string-backed enums and config types from database column values.
pub trait FromDb: Sized {
    fn from_db(s: Option<&str>) -> Self;
    fn from_db_opt(s: Option<&str>) -> Option<Self>;
}

impl<T> FromDb for T
where
    T: Default + std::str::FromStr,
{
    #[inline]
    fn from_db(s: Option<&str>) -> Self {
        s.and_then(|v| v.parse().ok()).unwrap_or_default()
    }

    #[inline]
    fn from_db_opt(s: Option<&str>) -> Option<Self> {
        s.and_then(|v| v.parse().ok())
    }
}

/// Implements `From<T>` conversions for enum variants, optionally applying
/// a mapping function or expression.
#[macro_export]
macro_rules! impl_enum_from {
    (
        $target:ident {
            $(
                $variant:ident($source:ty $(=> $map:expr)?)$(,)?
            )*
        }
    ) => {
        $(
            impl From<$source> for $target {
                #[inline]
                fn from(v: $source) -> Self {
                    $crate::impl_enum_from!(@apply v, $target, $variant $(, $map)?)
                }
            }
        )*
    };
    (@apply $val:ident, $target:ident, $variant:ident) => {
        $target::$variant($val)
    };
    (@apply $val:ident, $target:ident, $variant:ident, $map:expr) => {
        $target::$variant(($map)($val))
    };
}

/// Helper macro to compile a literal regular expression invariant without `.expect()`.
///
/// Panics if the regular expression pattern is invalid, representing an unrecoverable
/// compile-time programmer invariant violation.
#[macro_export]
macro_rules! static_regex {
    ($pattern:expr $(,)?) => {
        match ::regex::Regex::new($pattern) {
            Ok(r) => r,
            Err(e) => panic!("literal regex must compile: {e}"),
        }
    };
}

#[cfg(test)]
#[path = "../tests/unit/macros.rs"]
mod tests;
