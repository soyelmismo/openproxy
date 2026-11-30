#[derive(Debug, PartialEq)]
enum TestEnum {
    Text(String),
    Num(u32),
}

impl_enum_from! {
    TestEnum {
        Text(String),
        Text(&str => ToString::to_string),
        Num(u32),
    }
}

#[test]
fn test_impl_enum_from() {
    let a: TestEnum = "hello".into();
    assert_eq!(a, TestEnum::Text("hello".to_string()));

    let b: TestEnum = String::from("world").into();
    assert_eq!(b, TestEnum::Text("world".to_string()));

    let c: TestEnum = 42u32.into();
    assert_eq!(c, TestEnum::Num(42));
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StringErrorEnum {
        Alpha => "alpha" | "a",
        Beta => "beta",
    }
    error: "string_error_enum"
}

#[test]
fn test_impl_string_enum_error_branch() {
    use std::str::FromStr;

    // as_str & Display
    assert_eq!(StringErrorEnum::Alpha.as_str(), "alpha");
    assert_eq!(StringErrorEnum::Beta.as_str(), "beta");
    assert_eq!(format!("{}", StringErrorEnum::Alpha), "alpha");
    assert_eq!(format!("{}", StringErrorEnum::Beta), "beta");

    // parse with main string and alias
    assert_eq!(StringErrorEnum::parse("alpha"), Ok(StringErrorEnum::Alpha));
    assert_eq!(StringErrorEnum::parse("a"), Ok(StringErrorEnum::Alpha));
    assert_eq!(StringErrorEnum::parse("beta"), Ok(StringErrorEnum::Beta));

    // FromStr
    assert_eq!(
        StringErrorEnum::from_str("alpha"),
        Ok(StringErrorEnum::Alpha)
    );
    assert_eq!("a".parse::<StringErrorEnum>(), Ok(StringErrorEnum::Alpha));
    assert_eq!("beta".parse::<StringErrorEnum>(), Ok(StringErrorEnum::Beta));

    // error case
    let err = StringErrorEnum::parse("unknown").unwrap_err();
    assert_eq!(err, "invalid string_error_enum: unknown");
    let from_str_err = "bad_val".parse::<StringErrorEnum>().unwrap_err();
    assert_eq!(from_str_err, "invalid string_error_enum: bad_val");
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CoreErrorEnum {
        First => "first" | "1",
        Second => "second"
    }
    core_error: "core_error_enum"
}

#[test]
fn test_impl_string_enum_core_error_branch() {
    use crate::error::CoreError;
    use std::str::FromStr;

    // as_str & Display
    assert_eq!(CoreErrorEnum::First.as_str(), "first");
    assert_eq!(CoreErrorEnum::Second.as_str(), "second");
    assert_eq!(format!("{}", CoreErrorEnum::First), "first");
    assert_eq!(format!("{}", CoreErrorEnum::Second), "second");

    // parse with main string and alias
    assert_eq!(CoreErrorEnum::parse("first").unwrap(), CoreErrorEnum::First);
    assert_eq!(CoreErrorEnum::parse("1").unwrap(), CoreErrorEnum::First);
    assert_eq!(
        CoreErrorEnum::parse("second").unwrap(),
        CoreErrorEnum::Second
    );

    // FromStr
    assert_eq!(
        CoreErrorEnum::from_str("first").unwrap(),
        CoreErrorEnum::First
    );
    assert_eq!("1".parse::<CoreErrorEnum>().unwrap(), CoreErrorEnum::First);
    assert_eq!(
        "second".parse::<CoreErrorEnum>().unwrap(),
        CoreErrorEnum::Second
    );

    // CoreError validation error
    let err = CoreErrorEnum::parse("bad").unwrap_err();
    match err {
        CoreError::Validation(msg) => assert_eq!(msg, "invalid core_error_enum: bad"),
        other => panic!("expected Validation error, got {other:?}"),
    }

    let from_str_err = "bad2".parse::<CoreErrorEnum>().unwrap_err();
    match from_str_err {
        CoreError::Validation(msg) => assert_eq!(msg, "invalid core_error_enum: bad2"),
        other => panic!("expected Validation error, got {other:?}"),
    }
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum DefaultableEnum {
        #[default]
        Standard => "standard",
        Enhanced => "enhanced",
    }
    error: "defaultable_enum"
}

#[test]
fn test_impl_string_enum_from_db() {
    use super::FromDb;

    assert_eq!(
        DefaultableEnum::from_db(Some("enhanced")),
        DefaultableEnum::Enhanced
    );
    assert_eq!(
        DefaultableEnum::from_db(Some("unknown")),
        DefaultableEnum::Standard
    );
    assert_eq!(DefaultableEnum::from_db(None), DefaultableEnum::Standard);

    assert_eq!(
        DefaultableEnum::from_db_opt(Some("enhanced")),
        Some(DefaultableEnum::Enhanced)
    );
    assert_eq!(DefaultableEnum::from_db_opt(Some("unknown")), None);
    assert_eq!(DefaultableEnum::from_db_opt(None), None);
}

#[test]
fn test_from_db_primitive_types() {
    use super::FromDb;

    assert_eq!(i32::from_db(Some("123")), 123);
    assert_eq!(i32::from_db(Some("invalid")), 0);
    assert_eq!(i32::from_db(None), 0);

    assert_eq!(i32::from_db_opt(Some("123")), Some(123));
    assert_eq!(i32::from_db_opt(Some("invalid")), None);
    assert_eq!(i32::from_db_opt(None), None);

    assert!(bool::from_db(Some("true")));
    assert!(!bool::from_db(Some("false")));
    assert!(!bool::from_db(Some("not_bool")));
    assert!(!bool::from_db(None));
}
