use photonyx_sql_shared::{
    compare::{drift, normalize_expr},
    schema::*,
};

#[test]
fn expressions_are_compared_as_rewritten_by_databases() {
    // MySQL 8 keeps the quotes escaped in information_schema
    for (a, b) in [
        ("price * qty", "(`price` * `qty`)"),
        ("(price*qty) + 1", "((`price` * `qty`) + 1)"),
        (
            "upper(concat('a', 'b'))",
            "upper(concat(_utf8mb4\\'a\\',_utf8mb4\\'b\\'))",
        ),
        ("UUID()", "uuid()"),
        ("concat(code, 'X Y')", "concat(`code`,_utf8mb4'X Y')"),
    ] {
        assert_eq!(normalize_expr(a), normalize_expr(b), "{a} vs {b}");
    }

    assert_ne!(
        normalize_expr("concat(a, 'X Y')"),
        normalize_expr("concat(a, 'x y')")
    );
    // MariaDB returns `upper` as `ucase`
    assert_eq!(normalize_expr("(a) + (b)"), "a+b");
    assert_eq!(
        normalize_expr("((price * qty) + 1)"),
        normalize_expr("price*qty+1")
    );
    assert_eq!(
        normalize_expr("concat('#', upper(code))"),
        normalize_expr("concat('#',ucase(`code`))")
    );
    assert_eq!(
        normalize_expr("upper(concat('(', a))"),
        "upper(concat('(',a))"
    );
    // a column named like an introducer is not one
    assert_eq!(normalize_expr("_utf8mb4 + 1"), "_utf8mb4+1");

    assert_eq!(
        normalize_expr("('#'::text || upper((code)::text))"),
        normalize_expr("'#' || upper(code)")
    );
    assert_eq!(normalize_expr("'a::b'::character varying(10)"), "'a::b'");
    assert_eq!(normalize_expr("(x)::\"Type\"[] + 1"), "x+1");
}

#[test]
fn drift_ignores_rewritten_expressions() {
    let column = |name: &str, nullable: bool| {
        ColumnSchema::new(
            name,
            ColumnType::Int {
                size: IntSize::Normal,
                unsigned: true,
            },
            nullable,
        )
    };
    let table = |columns: Vec<ColumnSchema>| {
        let mut table = TableSchema::new("t");
        table.columns = columns;
        let mut schema = DbSchema::default();
        schema.tables.insert("t".to_owned(), table);
        schema
    };

    let model = table(vec![
        ColumnSchema {
            generated: Some(Generated {
                expr: "price * qty".to_owned(),
                stored: true,
            }),
            ..column("total", true)
        },
        ColumnSchema {
            default: Some(DefaultValue::Expr("uuid()".to_owned())),
            ..column("code", false)
        },
    ]);
    let database = table(vec![
        ColumnSchema {
            generated: Some(Generated {
                expr: "(`price` * `qty`)".to_owned(),
                stored: true,
            }),
            ..column("total", true)
        },
        ColumnSchema {
            default: Some(DefaultValue::Expr("uuid()".to_owned())),
            ..column("code", false)
        },
    ]);
    assert!(drift(&database, &model).is_empty());

    let virtual_db = table(vec![
        ColumnSchema {
            generated: Some(Generated {
                expr: "price * qty".to_owned(),
                stored: false,
            }),
            ..column("total", true)
        },
        ColumnSchema {
            default: Some(DefaultValue::Expr("uuid()".to_owned())),
            ..column("code", false)
        },
    ]);
    assert_eq!(drift(&virtual_db, &model).ops.len(), 1);
}
