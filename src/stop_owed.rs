//! Stops an agent whose task went to another agent, when the command that replaced it could not: Omnigent was away, or amh was killed in between.
//! Otherwise 2 agents work on one task.

use crate::{omnigent, store::Store};

type Settings = std::collections::BTreeMap<String, String>;

const PREFIX: &str = "stop:";
/// The replacing command stops the old agent itself; only later is it done here.
const WAIT_S: i64 = 120;
const GIVE_UP_S: i64 = 24 * 3600;

/// The record that says when the agent at `address` was replaced; `Store::save` writes it together with the new address.
pub fn key(address: &str) -> String {
    format!("{PREFIX}{address}")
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
    Ok(log)
}
