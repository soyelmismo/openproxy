//! Declarative macros for database repository operations.

/// Generates single-column update functions for a database table.
///
/// Supports optional value transformation and optional `not_found` validation
/// when `affected == 0`.
#[macro_export]
macro_rules! define_column_updaters {
    // Pattern with not_found check (returns error if affected rows == 0)
    (
        table: $table:expr,
        id_type: $id_type:ty,
        id_field: |$id:ident| $id_val:expr,
        not_found: |$nf_id:ident| $nf_err:expr,
        $(
            $(#[$meta:meta])*
            $vis:vis fn $fn_name:ident ( $val_ident:ident : $val_type:ty $(=> $transform:expr)? ) => $col:expr;
        )*
    ) => {
        $(
            $(#[$meta])*
            $vis fn $fn_name(conn: &rusqlite::Connection, id: $id_type, $val_ident: $val_type) -> openproxy_types::Result<()> {
                let val = {
                    $( let $val_ident = $transform; )?
                    $val_ident
                };
                let id_raw = { let $id = id; $id_val };
                let sql = concat!("UPDATE ", $table, " SET ", $col, " = ?1 WHERE id = ?2");
                let affected = conn.execute(sql, rusqlite::params![val, id_raw])
                    .map_err(|e| $crate::error::map_db_error_ctx(format!(
                        "update {} for {} {}",
                        $col, $table, id_raw
                    ))(e))?;
                $crate::crud::check_affected(affected, || { let $nf_id = id; $nf_err })
            }
        )*
    };
    // Pattern without not_found check (e.g. combo_targets legacy semantics)
    (
        table: $table:expr,
        id_type: $id_type:ty,
        id_field: |$id:ident| $id_val:expr,
        $(
            $(#[$meta:meta])*
            $vis:vis fn $fn_name:ident ( $val_ident:ident : $val_type:ty $(=> $transform:expr)? ) => $col:expr;
        )*
    ) => {
        $(
            $(#[$meta])*
            $vis fn $fn_name(conn: &rusqlite::Connection, id: $id_type, $val_ident: $val_type) -> openproxy_types::Result<()> {
                let val = {
                    $( let $val_ident = $transform; )?
                    $val_ident
                };
                let id_raw = { let $id = id; $id_val };
                let sql = concat!("UPDATE ", $table, " SET ", $col, " = ?1 WHERE id = ?2");
                conn.execute(sql, rusqlite::params![val, id_raw])
                    .map_err(|e| $crate::error::map_db_error_ctx(format!(
                        "update {} for {} {}",
                        $col, $table, id_raw
                    ))(e))?;
                Ok(())
            }
        )*
    };
}

#[cfg(test)]
#[path = "../tests/unit/macros.rs"]
mod tests;
