//! A scripted network for the tests: answers in order, remembers the requests, never waits.
#![allow(dead_code)]
use kb_assistant::{Failure, HttpClient, Request, Response};
use std::collections::VecDeque;
use std::sync::Mutex;

pub enum Answer {
    Reply(u16, Vec<(&'static str, &'static str)>, String),
    Fail(Failure),
}

pub fn reply(status: u16, body: &str) -> Answer {
    Answer::Reply(status, Vec::new(), body.to_owned())
}

pub struct Script {
    answers: Mutex<VecDeque<Answer>>,
    pub seen: Mutex<Vec<Request>>,
    pub pauses: Mutex<Vec<u64>>,
}

impl Script {
    pub fn new(answers: Vec<Answer>) -> Self {
        Self { answers: Mutex::new(answers.into()), seen: Mutex::default(), pauses: Mutex::default() }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

impl HttpClient for Script {
    fn send(&self, req: Request) -> Result<Response, Failure> {
        self.seen.lock().unwrap().push(req);
        match self.answers.lock().unwrap().pop_front().expect("an answer is left") {
            Answer::Reply(status, headers, body) => Ok(Response {
                status,
                headers: headers.into_iter().map(|(n, v)| (n.to_owned(), v.to_owned())).collect(),
                body: body.into_bytes(),
            }),
            Answer::Fail(f) => Err(f),
        }
    }

    fn stream(&self, req: Request, cancelled: &dyn Fn() -> bool, line: &mut dyn FnMut(&str)) -> Result<u16, Failure> {
        self.seen.lock().unwrap().push(req);
        match self.answers.lock().unwrap().pop_front().expect("an answer is left") {
            Answer::Reply(status, _, body) => {
                for text in body.lines() {
                    if cancelled() {
                        return Err(Failure::Cancelled);
                    }
                    line(text);
                }
                Ok(status)
            }
            Answer::Fail(f) => Err(f),
        }
    }

    fn pause(&self, ms: u64, _cancelled: &dyn Fn() -> bool) -> bool {
        self.pauses.lock().unwrap().push(ms);
        true
    }
}
