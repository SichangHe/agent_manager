//! Stops an agent whose task went to another agent, when the command that replaced it could not: Omnigent was away, or amh was killed in between.
//! Otherwise 2 agents work on one task.
//!
//! Also looks back at every agent that was stopped or whose task was closed: what it had not read by then is given back (`outbox::give_back_unread`).

use crate::{omnigent, store::Store};

type Settings = std::collections::BTreeMap<String, String>;

const PREFIX: &str = "stop:";
const LOOK_BACK: &str = "unread:";
/// The replacing command stops the old agent itself; only later is it done here.
const WAIT_S: i64 = 120;
const GIVE_UP_S: i64 = 24 * 3600;

/// The record that says when the agent at `address` was replaced; `Store::save` writes it together with the new address.
pub fn key(address: &str) -> String {
    format!("{PREFIX}{address}")
}

/// Remember that the agent at `address` is being stopped, to look later for what it had not read. Before the stop: amh may be killed right after it.
// Later, as a send may be on its way just now, and as the agent that closes its own task ends with this command.
pub fn look_back(store: &Store, address: &str) -> Result<(), String> {
    match store.database()? {
        Some(database) if address.starts_with(omnigent::PREFIX) => database.set_record(&format!("{LOOK_BACK}{address}"), &crate::replies::now_s().to_string()),
        _ => Ok(()),
    }
}

/// One pass of the watcher's scan: the lines to log.
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Result<Vec<String>, String> {
    let Some(database) = store.database()? else { return Ok(vec![]) };
    let mut log = vec![];
    for (address, replaced_s) in database.records_from(PREFIX)? {
        let age_s = now_s - replaced_s.parse().unwrap_or(0);
        if age_s < WAIT_S {
            continue;
        }
        // The task may have gone back to it.
        if omnigent::superseded_in(store, &address).is_some() {
            match omnigent::stop(settings, &address) {
                Ok(_) => {}
                Err(error) if omnigent::no_answer(&error) && age_s < GIVE_UP_S => {
                    log.push(format!("the replaced agent {address} is not stopped yet: {error}"));
                    continue;
                }
                Err(error) => log.push(format!("the replaced agent {address} could not be stopped: {error}")),
            }
            match crate::daemon::outbox::pass_on_unread(settings, store, &address) {
                Ok(0) => {}
                Ok(n) => log.push(format!("{n} messages that the replaced agent {address} had not read go to the fresh agent")),
                Err(error) if age_s < GIVE_UP_S => {
                    log.push(format!("what the replaced agent {address} had not read is not known yet: {error}"));
                    continue;
                }
                Err(error) => log.push(format!("what the replaced agent {address} had not read could not be found out: {error}")),
            }
        }
        database.delete_record(&key(&address))?;
    }
    for (address, stopped_s) in database.records_from(LOOK_BACK)? {
        let at_s: i64 = stopped_s.parse().unwrap_or(0);
        let age_s = now_s - at_s;
        if age_s < WAIT_S {
            continue;
        }
        // What a replaced agent had not read goes to the fresh one, see above.
        if omnigent::superseded_in(store, &address).is_none() {
            match crate::daemon::outbox::give_back_unread(settings, store, &address, at_s) {
                Ok((lines, later)) => {
                    log.extend(lines);
                    if later && (age_s < GIVE_UP_S || omnigent::held(&address).is_some()) {
                        continue;
                    }
                    if later {
                        log.push(format!("messages still wait for {address}, which was stopped a day ago"));
                    }
                }
                Err(error) if age_s < GIVE_UP_S => {
                    log.push(format!("what {address} had not read when it was stopped is not known yet: {error}"));
                    continue;
                }
                Err(error) => log.push(format!("what {address} had not read when it was stopped could not be found out: {error}")),
            }
        }
        // Stopped once more meanwhile: that stop is looked at later.
        database.delete_record_if(&format!("{LOOK_BACK}{address}"), &stopped_s)?;
    }
    Ok(log)
}
