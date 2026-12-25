use serde::{Deserialize, Serialize};
use std::io;
use yalis_core::{DATAGRAM_CAP, Snapshot};
use yalis_runtime::{HostEffects, fault_code, fault_from_code};
use yalis_service::{SourceCommand, SourceEvent};
use yalis_wire::{Assembler, Frame, decode, encode, fragment};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum SourceRequest {
    Coordinate {
        request: u64,
        activation: u64,
        instruction: yalis_service::multi_peer::CaptureInstruction,
    },
    Attach {
        frame: Vec<u8>,
    },
    Switch {
        session: [u8; 16],
        from: yalis_service::ConfiguredRole,
        route: u64,
    },
    Paste {
        session: [u8; 16],
        from: yalis_service::ConfiguredRole,
        route: u64,
    },
    Receive {
        frame: Vec<u8>,
    },
    Probe {
        id: u64,
    },
    Detach {
        session: [u8; 16],
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum SourceReply {
    Coordinate {
        report: yalis_service::multi_peer::CaptureReport,
    },
    Attached {
        frame: Vec<u8>,
    },
    Effects {
        control: Vec<Vec<u8>>,
        input: Vec<Vec<u8>>,
        snapshots: Vec<Vec<Vec<u8>>>,
        fault: Option<u16>,
    },
    Progress {
        id: u64,
    },
    Detached {
        session: [u8; 16],
        confirmed: bool,
    },
}
fn err(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}
impl SourceRequest {
    pub fn from_command(command: SourceCommand) -> io::Result<Self> {
        Ok(match command {
            SourceCommand::Coordinate {
                request,
                activation,
                instruction,
            } => Self::Coordinate {
                request,
                activation,
                instruction,
            },
            SourceCommand::Attach(frame) => Self::Attach {
                frame: encode(&frame).map_err(err)?,
            },
            SourceCommand::Receive(frame) => Self::Receive {
                frame: encode(&frame).map_err(err)?,
            },
            SourceCommand::Switch {
                session,
                from,
                route,
            } => Self::Switch {
                session,
                from,
                route,
            },
            SourceCommand::Paste {
                session,
                from,
                route,
            } => Self::Paste {
                session,
                from,
                route,
            },
            SourceCommand::Probe { id } => Self::Probe { id },
            SourceCommand::Detach { session } => Self::Detach { session },
        })
    }
    pub fn into_command(self) -> io::Result<SourceCommand> {
        Ok(match self {
            Self::Coordinate {
                request,
                activation,
                instruction,
            } if request > 0 => SourceCommand::Coordinate {
                request,
                activation,
                instruction,
            },
            Self::Attach { frame } => SourceCommand::Attach(decode(&frame).map_err(err)?),
            Self::Receive { frame } => SourceCommand::Receive(decode(&frame).map_err(err)?),
            Self::Switch {
                session,
                from,
                route,
            } => SourceCommand::Switch {
                session,
                from,
                route,
            },
            Self::Paste {
                session,
                from,
                route,
            } => SourceCommand::Paste {
                session,
                from,
                route,
            },
            Self::Probe { id } if id > 0 && id < u64::MAX => SourceCommand::Probe { id },
            Self::Detach { session } => SourceCommand::Detach { session },
            _ => return Err(err("Invalid source progress request")),
        })
    }
}
fn frames(bytes: Vec<Vec<u8>>) -> io::Result<Vec<Frame>> {
    if bytes.len() > 64 {
        return Err(err("Source effect frame limit"));
    }
    bytes.into_iter().map(|b| decode(&b).map_err(err)).collect()
}
fn snapshot(parts: Vec<Vec<u8>>) -> io::Result<Snapshot> {
    if parts.is_empty() || parts.len() > yalis_core::MAX_PARTS {
        return Err(err("Source snapshot part limit"));
    }
    let mut assembly = None;
    let mut result = None;
    for bytes in parts {
        let Frame::SnapshotPart(part) = decode(&bytes).map_err(err)? else {
            return Err(err("Expected source snapshot part"));
        };
        if result.is_some() {
            return Err(err("Trailing source snapshot parts"));
        }
        let assembler = assembly.get_or_insert_with(|| Assembler::new(part.epoch));
        result = assembler.push(part, 0).map_err(err)?;
    }
    result.ok_or_else(|| err("Incomplete source snapshot"))
}
impl SourceReply {
    pub fn from_event(event: SourceEvent) -> io::Result<Self> {
        Ok(match event {
            SourceEvent::Coordinate(report) => Self::Coordinate { report },
            SourceEvent::Attached(frame) => Self::Attached {
                frame: encode(&frame).map_err(err)?,
            },
            SourceEvent::Progress { id } => Self::Progress { id },
            SourceEvent::Detached { session, confirmed } => Self::Detached { session, confirmed },
            SourceEvent::Effects(effects) => {
                if effects.control.len() > 64
                    || effects.input.len() > 64
                    || effects.snapshots.len() > 8
                {
                    return Err(err("Source effect limit"));
                }
                Self::Effects {
                    control: effects
                        .control
                        .iter()
                        .map(|f| encode(f).map_err(err))
                        .collect::<io::Result<_>>()?,
                    input: effects
                        .input
                        .iter()
                        .map(|f| encode(f).map_err(err))
                        .collect::<io::Result<_>>()?,
                    snapshots: effects
                        .snapshots
                        .iter()
                        .map(|s| {
                            fragment(s, DATAGRAM_CAP)
                                .map_err(err)?
                                .iter()
                                .map(|f| encode(f).map_err(err))
                                .collect()
                        })
                        .collect::<io::Result<_>>()?,
                    fault: effects.fault.map(fault_code),
                }
            }
        })
    }
    pub fn into_event(self) -> io::Result<SourceEvent> {
        Ok(match self {
            Self::Coordinate { report } => SourceEvent::Coordinate(report),
            Self::Attached { frame } => SourceEvent::Attached(decode(&frame).map_err(err)?),
            Self::Progress { id } => SourceEvent::Progress { id },
            Self::Detached { session, confirmed } => SourceEvent::Detached { session, confirmed },
            Self::Effects {
                control,
                input,
                snapshots,
                fault,
            } => {
                if snapshots.len() > 8 {
                    return Err(err("Source snapshot batch limit"));
                }
                SourceEvent::Effects(HostEffects {
                    control: frames(control)?,
                    input: frames(input)?,
                    snapshots: snapshots
                        .into_iter()
                        .map(snapshot)
                        .collect::<io::Result<_>>()?,
                    fault: fault
                        .map(|code| {
                            fault_from_code(code).ok_or_else(|| err("Unknown source fault code"))
                        })
                        .transpose()?,
                    needs_capture_barrier: false,
                })
            }
        })
    }
}

/// Keep physical records intact. Only consecutive, same-route records may share
/// a wire frame. A control, snapshot or progress report is an ordering boundary.
#[cfg(any(windows, test))]
pub(crate) fn push_physical_effect(batch: &mut Vec<HostEffects>, mut next: HostEffects) {
    fn records(
        effect: &mut HostEffects,
    ) -> Option<(yalis_core::Epoch, &mut Vec<yalis_core::Record>)> {
        if !effect.control.is_empty()
            || !effect.snapshots.is_empty()
            || effect.fault.is_some()
            || effect.needs_capture_barrier
        {
            return None;
        }
        match effect.input.as_mut_slice() {
            [Frame::Records { epoch, records }] => Some((*epoch, records)),
            _ => None,
        }
    }
    if let Some((epoch, incoming)) = records(&mut next)
        && let Some((previous, tail)) = batch.last_mut().and_then(records)
        && previous == epoch
        && tail.len() + incoming.len() <= yalis_core::MAX_RECENT
    {
        tail.append(incoming);
        return;
    }
    batch.push(next);
}

#[cfg(any(windows, test))]
#[derive(Default)]
pub(crate) struct SourceReplies {
    pending: std::collections::VecDeque<SourceReply>,
}

#[cfg(any(windows, test))]
impl SourceReplies {
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Keep the service channel and private packet bounded. Overflow stays in
    /// the helper, ahead of the next poll's events, including progress echoes.
    pub fn batch(&mut self, incoming: Vec<SourceReply>) -> io::Result<Vec<SourceReply>> {
        if self.pending.len() + incoming.len() > yalis_core::MAX_RECORDS {
            return Err(err("Source reply backlog exhausted"));
        }
        self.pending.extend(incoming);
        // JSON encodes each wire byte as at most three digits and a comma.
        // Reserve space for wrappers, nested array delimiters and session status.
        let mut budget = crate::GUARD_PACKET_LIMIT - 4096;
        let mut count = 0;
        // Leave half of the 64-slot event channel for the preceding poll.
        for reply in self.pending.iter().take(32) {
            let bytes = match reply {
                SourceReply::Effects {
                    control,
                    input,
                    snapshots,
                    ..
                } => control
                    .iter()
                    .chain(input)
                    .chain(snapshots.iter().flatten())
                    .map(Vec::len)
                    .sum(),
                SourceReply::Attached { frame } => frame.len(),
                _ => 0,
            };
            let Some(rest) = budget.checked_sub(1024 + 4 * bytes) else {
                break;
            };
            budget = rest;
            count += 1;
        }
        if count == 0 && !self.pending.is_empty() {
            // A single legal reply can exceed the conservative estimate.
            // The pipe still enforces the exact serialized limit.
            count = 1;
        }
        Ok(self.pending.drain(..count).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yalis_core::{Change, Epoch, Input, MAX_RECORDS, Record};

    fn physical(epoch: Epoch, seq: u64) -> HostEffects {
        let change = match seq {
            32 => Change::Down {
                input: Input::key(4),
                press: 32,
            },
            33 => Change::Up {
                input: Input::key(4),
                press: 32,
            },
            64 => Change::Down {
                input: Input::Button(1),
                press: 64,
            },
            66 => Change::Up {
                input: Input::Button(1),
                press: 64,
            },
            67 => Change::Wheel {
                horizontal: 0,
                vertical: 120,
            },
            _ => Change::Motion {
                x: seq as i32,
                y: -1,
            },
        };
        let record = Record {
            seq,
            source_tick: seq,
            change,
        };
        HostEffects {
            input: vec![Frame::Records {
                epoch,
                records: vec![record],
            }],
            ..Default::default()
        }
    }

    #[test]
    fn capture_bursts_preserve_every_record_and_progress_barrier() {
        let epoch = Epoch {
            session: [1; 16],
            route: 1,
        };
        for size in [65, 256, MAX_RECORDS] {
            let mut effects = Vec::new();
            let mut expected = Vec::new();
            for seq in 1..=size as u64 {
                let event = physical(epoch, seq);
                let Frame::Records { records, .. } = &event.input[0] else {
                    unreachable!()
                };
                expected.extend_from_slice(records);
                push_physical_effect(&mut effects, event);
            }
            assert_eq!(effects.len(), size.div_ceil(yalis_core::MAX_RECENT));
            let mut incoming: Vec<_> = effects
                .into_iter()
                .map(|effect| SourceReply::from_event(SourceEvent::Effects(effect)).unwrap())
                .collect();
            incoming.push(SourceReply::Progress { id: 1 });
            let mut replies = SourceReplies::default();
            let mut batch = replies.batch(incoming).unwrap();
            assert_eq!(replies.pending() > 0, size == MAX_RECORDS);
            let mut received = Vec::new();
            let mut progress = Vec::new();
            let mut subsequent = vec![SourceReply::Progress { id: 2 }];
            while !batch.is_empty() {
                assert!(batch.len() <= 64);
                let packet = crate::packet(&batch).unwrap();
                let decoded: Vec<SourceReply> = serde_json::from_slice(&packet[4..]).unwrap();
                for item in decoded {
                    match item.into_event().unwrap() {
                        SourceEvent::Effects(effect) => {
                            for frame in effect.input {
                                let Frame::Records {
                                    epoch: route,
                                    records,
                                } = frame
                                else {
                                    panic!()
                                };
                                assert_eq!(route, epoch);
                                received.extend(records);
                            }
                        }
                        SourceEvent::Progress { id } => {
                            assert_eq!(received.len(), size);
                            progress.push(id);
                        }
                        _ => panic!(),
                    }
                }
                batch = replies.batch(std::mem::take(&mut subsequent)).unwrap();
            }
            assert_eq!(received, expected);
            assert_eq!(progress, vec![1, 2]);
        }
    }

    #[test]
    fn mixed_replies_carry_over_in_fifo_order() {
        let mut queue = SourceReplies::default();
        let mut replies = Vec::new();
        for ids in [1..=65, 66..=140] {
            replies.extend(
                queue
                    .batch(ids.map(|id| SourceReply::Progress { id }).collect())
                    .unwrap(),
            );
        }
        while queue.pending() > 0 {
            replies.extend(queue.batch(vec![]).unwrap());
        }
        assert_eq!(replies.len(), 140);
        for (offset, reply) in replies.into_iter().enumerate() {
            assert!(matches!(reply, SourceReply::Progress {id} if id == offset as u64 + 1));
        }
    }

    #[test]
    fn source_batches_respect_route_and_fault_boundaries() {
        let first = Epoch {
            session: [2; 16],
            route: 1,
        };
        let second = Epoch { route: 2, ..first };
        let mut effects = vec![physical(first, 1)];
        push_physical_effect(&mut effects, physical(second, 1));
        let mut fault = physical(second, 2);
        fault.fault = Some(yalis_core::Fault::Disconnected);
        push_physical_effect(&mut effects, fault);
        push_physical_effect(&mut effects, physical(second, 3));
        assert_eq!(effects.len(), 4);
    }
}
