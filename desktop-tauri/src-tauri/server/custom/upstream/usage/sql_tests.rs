use super::*;
use crate::server::core::model_pricing::{ModelPrice, ModelPricingSettings};
use crate::server::request_stats::report::{entry_json, list_entry_json};

#[test]
fn host_credit_legacy_and_reprice_are_independent() -> rusqlite::Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::server::db::schema::migrate(&conn)?;
    conn.execute_batch(
        "INSERT INTO requests (id,ts,model,provider,status,prompt_tokens,credit,cost_usd) VALUES
        ('legacy',1,'m','fixture',200,1000000,0.25,1.75);
        INSERT INTO requests (id,ts,model,provider,status,prompt_tokens,credit,credit_source) VALUES
        ('tagged',2,'m','fixture',200,1000000,3.5,'future-tag');",
    )?;
    let pricing = ModelPricingSettings {
        model_prices: [(
            "fixture/m".into(),
            ModelPrice {
                input: 2.0,
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    let rows = select_between_with_row_id(&conn, 0, 3, false)?;
    assert_eq!(rows.len(), 2);
    let plan = FilterPlan::of(&RequestQuery::default());
    let list = select_page_list_desc(&conn, &plan, 0, 5)?;
    for ((row_id, compact), id, tag, amount) in [
        (&rows[0], "legacy", "", 0.25),
        (&rows[1], "tagged", "future-tag", 3.5),
    ] {
        assert_eq!(compact.id, id);
        update_request_cost(&conn, *row_id, Some(4.0))?;
        let (_, full) = select_detail_by_id(&conn, id, None)?.unwrap();
        assert_eq!(full.cost_usd, Some(4.0));
        let light = list_entry_json(list.iter().find(|r| r.id == id).unwrap(), &pricing);
        for projected in [light, entry_json(&full, &pricing)] {
            assert_eq!(projected["costUsd"].as_f64(), Some(2.0));
            assert_eq!(projected["credit"].as_f64(), Some(amount));
            assert_eq!(projected["creditSource"].as_str(), Some(tag));
        }
    }
    Ok(())
}
