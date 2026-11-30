use super::*;

#[test]
fn test_in_placeholders() {
    assert_eq!(in_placeholders(0), "");
    assert_eq!(in_placeholders(1), "?");
    assert_eq!(in_placeholders(3), "?, ?, ?");
}

#[test]
fn test_values_placeholders() {
    assert_eq!(values_placeholders(0, 3), "");
    assert_eq!(values_placeholders(3, 0), "");
    assert_eq!(values_placeholders(1, 2), "(?, ?)");
    assert_eq!(values_placeholders(2, 3), "(?, ?, ?), (?, ?, ?)");
}

#[test]
fn test_build_insert_sql() {
    assert_eq!(
        build_insert_sql("INSERT INTO", "users", &["name", "age"], 2, None),
        "INSERT INTO users (name, age) VALUES (?, ?), (?, ?)"
    );
    assert_eq!(
        build_insert_sql(
            "INSERT OR IGNORE INTO",
            "users",
            &["name"],
            1,
            Some("RETURNING id")
        ),
        "INSERT OR IGNORE INTO users (name) VALUES (?) RETURNING id"
    );
}

#[test]
fn test_query_in_chunks() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)", [])
        .unwrap();

    for i in 1..=10 {
        conn.execute(
            "INSERT INTO items (id, name) VALUES (?, ?)",
            rusqlite::params![i, format!("item_{}", i)],
        )
        .unwrap();
    }

    let ids = vec![2, 4, 6, 8, 10];
    let names: Vec<String> = query_in_chunks(
        &conn,
        "SELECT name FROM items WHERE id IN ({}) ORDER BY id",
        &ids,
        2,
        |row| row.get(0),
    )
    .unwrap();

    assert_eq!(
        names,
        vec!["item_2", "item_4", "item_6", "item_8", "item_10"]
    );
}

#[test]
fn test_batch_insert() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, val INTEGER)",
        [],
    )
    .unwrap();

    let data = vec![("a", 10), ("b", 20), ("c", 30), ("d", 40)];
    let count = batch_insert(
        &conn,
        "INSERT INTO",
        "items",
        &["name", "val"],
        &data,
        None,
        |&(name, val), params| {
            params.push(name.to_string().into());
            params.push(val.into());
        },
    )
    .unwrap();

    assert_eq!(count, 4);

    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 4);
}

#[test]
fn test_sqlite_batch_insert_macro() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE records (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, score INTEGER)",
        [],
    )
    .unwrap();

    let data1 = vec![("user1", 100), ("user2", 200)];
    let count1 = sqlite_batch_insert!(
        &conn,
        "records",
        ["name", "score"],
        &data1,
        |&(n, s), params| {
            params.push(n.to_string().into());
            params.push(s.into());
        }
    )
    .unwrap();
    assert_eq!(count1, 2);

    let data2 = vec![("user2", 250), ("user3", 300)];
    let count2 = sqlite_batch_insert!(
        &conn,
        "INSERT OR IGNORE INTO",
        "records",
        ["name", "score"],
        &data2,
        |&(n, s), params| {
            params.push(n.to_string().into());
            params.push(s.into());
        }
    )
    .unwrap();
    assert_eq!(count2, 1);

    let data3 = vec![("user4", 400)];
    let count3 = sqlite_batch_insert!(
        &conn,
        prefix: "INSERT INTO",
        table: "records",
        cols: ["name", "score"],
        items: &data3,
        suffix: Some("ON CONFLICT(name) DO UPDATE SET score = excluded.score"),
        |&(n, s), params| {
            params.push(n.to_string().into());
            params.push(s.into());
        }
    )
    .unwrap();
    assert_eq!(count3, 1);

    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM records", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 4);
}

#[test]
fn test_batch_insert_multiple_chunks() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE big_items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, val INTEGER)",
        [],
    )
    .unwrap();

    let data: Vec<(String, i64)> = (0..1200).map(|i| (format!("item_{i}"), i as i64)).collect();

    let count = batch_insert(
        &conn,
        "INSERT INTO",
        "big_items",
        &["name", "val"],
        &data,
        None,
        |item, params| {
            params.push(item.0.clone().into());
            params.push(item.1.into());
        },
    )
    .unwrap();

    assert_eq!(count, 1200);

    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM big_items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 1200);
}
