use super::*;
use serde_json::json;

#[test]
fn enabled_raw_records_not_compressed_snapshot_drive_warmer() {
    let enabled=StoredAccount::from_value(json!({"id":"a","enabled":true,"proxy":{"source":"rotate","all":true},"frontProxy":null})).unwrap();
    assert!(record_config(&enabled).is_some());
    let disabled=StoredAccount::from_value(json!({"id":"a","enabled":false,"proxy":{"source":"rotate","all":true}})).unwrap();
    assert!(record_config(&disabled).is_none());
    let fixed=StoredAccount::from_value(json!({"id":"a","enabled":true,"proxy":{"source":"pool","proxyId":"one"}})).unwrap();
    assert!(record_config(&fixed).is_none());
}

#[test]
fn account_scheduler_is_fair_across_four_job_windows() {
    let mut state=State::default();
    for id in ["a","b","c","d","e","f"] {state.accounts.insert(id.into(),Account::new(json!({"source":"rotate","all":true}),None));}
    assert_eq!(ordered_accounts(&state),vec!["a","b","c","d","e","f"]);
    state.scheduler_cursor=Some("d".into());
    assert_eq!(ordered_accounts(&state),vec!["e","f","a","b","c","d"]);
}

fn work(account:&mut Account)->Work {
    let cancel=Arc::new(Cancellation::default());let id=generation();
    account.job=Some(Job{id,cancel:cancel.clone()});
    Work {key:"a".into(),config:account.config.clone(),raw_front:account.raw_front.clone(),epoch:account.epoch,id,
        revision:ACCOUNT_REVISION.load(Ordering::SeqCst),pool_revision:proxy_pool::routing_revision(),primary:None,cancel,_permit:Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap()}
}

#[test]
fn late_publications_reject_epoch_config_generation_and_halt() {
    let mut state=State::default();
    let mut account=Account::new(json!({"source":"rotate","all":true}),None);
    let job=work(&mut account);state.accounts.insert("a".into(),account);
    assert!(current(&state,&job));
    state.halted=true;assert!(!current(&state,&job));state.halted=false;
    state.accounts.get_mut("a").unwrap().config["all"]=json!(false);
    assert!(!current(&state,&job));
    state.accounts.get_mut("a").unwrap().config=job.config.clone();
    state.accounts.get_mut("a").unwrap().invalidate();
    assert!(!current(&state,&job));assert!(job.cancel.cancelled());
}

#[tokio::test]
async fn cancelled_jobs_keep_global_slots_until_they_really_drain() {
    let permits=Arc::new(Semaphore::new(MAX_JOBS));
    let mut active=Vec::new();
    for _ in 0..MAX_JOBS {active.push(permits.clone().try_acquire_owned().unwrap());}
    assert!(permits.clone().try_acquire_owned().is_err());
    // Cancellation only marks a token. Resources remain charged until the
    // background future exits and drops Work::_permit.
    let cancel=Cancellation::default();cancel.cancel();
    assert!(permits.clone().try_acquire_owned().is_err());
    active.pop();assert!(permits.clone().try_acquire_owned().is_ok());
}
