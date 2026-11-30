use super::*;

#[test]
fn test_db_table_roundtrip() {
    for &table in DbTable::ALL {
        let s = table.as_str();
        assert_eq!(DbTable::parse(s), Some(table));
        assert_eq!(table.to_string(), s);
        assert!(table.count_sql().starts_with("SELECT COUNT(*) FROM"));
    }
    assert_eq!(DbTable::parse("unknown_table"), None);
}

#[test]
fn test_count_table_rows() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE providers (id TEXT PRIMARY KEY)", [])
        .unwrap();
    conn.execute("INSERT INTO providers VALUES ('openai')", [])
        .unwrap();
    conn.execute("INSERT INTO providers VALUES ('anthropic')", [])
        .unwrap();

    let count = count_table_rows(&conn, DbTable::Providers).unwrap();
    assert_eq!(count, 2);
}
