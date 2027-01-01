//! `blob.put`, `blob.get` and `blob.delete` ([relay.md § Blobs](../../../../docs/protocol/relay.md#blobs), #12).
//!
//! Nothing from these requests is logged, and the pre-signed URLs only ever
//! go into the `ok` answer.

use std::collections::BTreeSet;

use batonly_core::types::{DeviceId, Uuid7};

use super::{Conn, Step};
use crate::blob::{BlobQuota, BlobRecord, Method, Presign, Reserve, new_blob_id};
use batonly_relay_client::frames::{BlobGetOk, BlobId, BlobPut, BlobPutOk, Empty, ErrorCode};

/// Seconds from `now` to `until`, rounded down, at least 1.
fn secs_until(now: i64, until: i64) -> u64 {
    u64::try_from((until - now) / 1000).unwrap_or(0).max(1)
}

impl Conn {
    /// Common checks: blobs on, and the device's blob rate.
    async fn blob_gate(&mut self, rid: &str) -> Option<Step> {
        if self.shared.blobs.is_none() {
            return Some(
                self.err(
                    rid,
                    ErrorCode::BadRequest,
                    "blob operations are not enabled on this relay",
                    None,
                )
                .await,
            );
        }
        let (device, now) = (self.s().device.clone(), self.now());
        if let Err(wait) = self.shared.take(&device, now, |r| &mut r.blob_ops) {
            return Some(
                self.err(rid, ErrorCode::RateLimited, "blob rate limit", Some(wait))
                    .await,
            );
        }
        None
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn blob_put(&mut self, rid: &str, b: BlobPut) -> Step {
        if let Some(step) = self.blob_gate(rid).await {
            return step;
        }
        let limits = self.shared.config.limits.clone();
        let cfg = self.shared.config.blobs.clone();
        // The smallest object: the header and one empty final chunk.
        let min = batonly_core::blob::ciphertext_len(0).unwrap_or(40);
        if b.size < min {
            return self
                .err(
                    rid,
                    ErrorCode::BadRequest,
                    "size is below the smallest blob object (40 bytes)",
                    None,
                )
                .await;
        }
        // A page uploads a friend's file: N22's size and lifetime, from
        // `[browser]`, the one place they are set (#1411).
        let browser = &self.shared.config.browser;
        let (file_max, file_ttl) = (
            browser.file_max_sealed(),
            browser.file_ttl_secs(limits.blob_max_ttl),
        );
        if self.browser && b.size > file_max {
            return self
                .err(
                    rid,
                    ErrorCode::TooLarge,
                    "a file from a web page is above browser.file_max_bytes, sealed",
                    None,
                )
                .await;
        }
        if b.size > limits.blob_max_size {
            return self
                .err(
                    rid,
                    ErrorCode::TooLarge,
                    "blob above limits.blob_max_size",
                    None,
                )
                .await;
        }
        if b.readers.is_empty() || b.readers.len() > cfg.max_readers as usize {
            return self
                .err(
                    rid,
                    ErrorCode::BadRequest,
                    "readers must list 1 to blobs.max_readers devices",
                    None,
                )
                .await;
        }
        let me = self.s().device.clone();
        let mut readers = BTreeSet::new();
        for r in &b.readers {
            match r.parse::<DeviceId>() {
                Ok(d) if d == me => {
                    return self
                        .err(
                            rid,
                            ErrorCode::BadRequest,
                            "the uploader cannot be a reader",
                            None,
                        )
                        .await;
                }
                Ok(d) => {
                    if !readers.insert(d) {
                        return self
                            .err(rid, ErrorCode::BadRequest, "duplicate reader", None)
                            .await;
                    }
                }
                Err(_) => {
                    return self
                        .err(
                            rid,
                            ErrorCode::BadRequest,
                            "a reader is not a device ID",
                            None,
                        )
                        .await;
                }
            }
        }
        let now = self.now();
        if b.expires_at <= now {
            return self
                .err(
                    rid,
                    ErrorCode::BadRequest,
                    "expires_at is not in the future",
                    None,
                )
                .await;
        }
        let max_ttl = if self.browser {
            file_ttl
        } else {
            limits.blob_max_ttl
        };
        let max_ttl_ms = i64::try_from(max_ttl)
            .unwrap_or(i64::MAX / 2000)
            .saturating_mul(1000);
        let expires_at = b.expires_at.min(now.saturating_add(max_ttl_ms));
        // Readers must be peers this device has allowed: blobs are for paired
        // devices, not a file host for anyone.
        let m = me.clone();
        let peers = match self.shared.mb(move |mb| mb.peers(&m)).await {
            Ok(p) => p,
            Err(e) => return self.internal(rid, &e).await,
        };
        if readers.iter().any(|r| !peers.contains(r)) {
            return self
                .err(
                    rid,
                    ErrorCode::NotAllowed,
                    "a reader is not on this device's allowlist",
                    None,
                )
                .await;
        }
        let id = new_blob_id(now);
        let rec = BlobRecord {
            id: id.clone(),
            uploader: me,
            readers: readers.into_iter().collect(),
            size: b.size,
            created_at: now,
            expires_at,
            doomed: false,
        };
        let quota = BlobQuota {
            bytes: limits.blob_bytes,
            items: limits.blob_items,
            total_bytes: cfg.max_total_bytes,
        };
        match self.shared.bi(move |ix| ix.reserve(&rec, &quota)).await {
            Some(Ok(Reserve::Reserved)) => {}
            Some(Ok(Reserve::QuotaExceeded)) => {
                return self
                    .err(
                        rid,
                        ErrorCode::QuotaExceeded,
                        "this device's blob quota is used up; delete blobs or wait for them to expire",
                        None,
                    )
                    .await;
            }
            Some(Ok(Reserve::StoreFull)) => {
                return self
                    .err(
                        rid,
                        ErrorCode::QuotaExceeded,
                        "this relay's blob store is full; try again later",
                        None,
                    )
                    .await;
            }
            Some(Err(e)) => return self.internal(rid, &e).await,
            None => unreachable!("blob_gate checked"),
        }
        let ttl = cfg.put_url_ttl_secs.min(secs_until(now, expires_at));
        let holder = self.s().device.clone();
        let blobs = self.shared.blobs.as_ref().expect("blob_gate checked");
        let url = blobs.store.presign(&Presign {
            method: Method::Put,
            key: &id,
            content_length: Some(b.size),
            now_ms: now,
            expires_secs: ttl,
            holder: Some(holder.as_str()),
        });
        let url = match url {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("{e}");
                let i = id.clone();
                let _ = self.shared.bi(move |ix| ix.doom(&i)).await;
                return self
                    .err(rid, ErrorCode::Internal, "blob storage error", None)
                    .await;
            }
        };
        let url_expires_at = now.saturating_add(i64::try_from(ttl).unwrap_or(0) * 1000);
        self.ok(
            rid,
            BlobPutOk {
                blob_id: id,
                url,
                method: "PUT".to_owned(),
                url_expires_at,
                expires_at,
            },
        )
        .await
    }

    /// `relay.not_found`, the same for a missing blob and for one this
    /// device may not see.
    async fn not_found(&mut self, rid: &str) -> Step {
        self.err(
            rid,
            ErrorCode::NotFound,
            "unknown, expired or deleted blob",
            None,
        )
        .await
    }

    /// The live record of `blob_id`, or the error answer to send.
    async fn live_blob(&mut self, rid: &str, blob_id: &str) -> Result<BlobRecord, Step> {
        if blob_id.parse::<Uuid7>().is_err() {
            return Err(self
                .err(rid, ErrorCode::BadRequest, "blob_id is not a UUIDv7", None)
                .await);
        }
        let id = blob_id.to_owned();
        let now = self.now();
        match self.shared.bi(move |ix| ix.get(&id)).await {
            Some(Ok(Some(r))) if !r.doomed && r.expires_at > now => Ok(r),
            Some(Ok(_)) => Err(self.not_found(rid).await),
            Some(Err(e)) => Err(self.internal(rid, &e).await),
            None => unreachable!("blob_gate checked"),
        }
    }

    /// Whether `me` may read `rec` as a reader: listed, and still on the
    /// uploader's allowlist (unpairing revokes access to blobs already
    /// shared). `Err` is the answer to send on a storage failure.
    async fn is_reader(&mut self, rid: &str, rec: &BlobRecord) -> Result<bool, Step> {
        let me = self.s().device.clone();
        if !rec.readers.contains(&me) {
            return Ok(false);
        }
        let up = rec.uploader.clone();
        match self.shared.mb(move |mb| mb.is_peer(&up, &me)).await {
            Ok(p) => Ok(p),
            Err(e) => Err(self.internal(rid, &e).await),
        }
    }

    pub(super) async fn blob_get(&mut self, rid: &str, b: BlobId) -> Step {
        if let Some(step) = self.blob_gate(rid).await {
            return step;
        }
        let rec = match self.live_blob(rid, &b.blob_id).await {
            Ok(r) => r,
            Err(step) => return step,
        };
        let me = self.s().device.clone();
        if rec.uploader != me {
            // A reader must be listed and still on the uploader's allowlist:
            // unpairing revokes access to blobs already shared.
            let allowed = match self.is_reader(rid, &rec).await {
                Ok(a) => a,
                Err(step) => return step,
            };
            if !allowed {
                // The same answer as for a missing blob, so a device that
                // may not read it cannot learn that it exists (#145 L6).
                return self.not_found(rid).await;
            }
        }
        let now = self.now();
        let ttl = self
            .shared
            .config
            .blobs
            .get_url_ttl_secs
            .min(secs_until(now, rec.expires_at));
        let blobs = self.shared.blobs.as_ref().expect("blob_gate checked");
        let url = match blobs.store.presign(&Presign {
            method: Method::Get,
            key: &rec.id,
            content_length: None,
            now_ms: now,
            expires_secs: ttl,
            holder: Some(me.as_str()),
        }) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("{e}");
                return self
                    .err(rid, ErrorCode::Internal, "blob storage error", None)
                    .await;
            }
        };
        self.ok(
            rid,
            BlobGetOk {
                url,
                url_expires_at: now.saturating_add(i64::try_from(ttl).unwrap_or(0) * 1000),
                size: rec.size,
                expires_at: rec.expires_at,
            },
        )
        .await
    }

    pub(super) async fn blob_delete(&mut self, rid: &str, b: BlobId) -> Step {
        if let Some(step) = self.blob_gate(rid).await {
            return step;
        }
        let rec = match self.live_blob(rid, &b.blob_id).await {
            Ok(r) => r,
            Err(step) => return step,
        };
        if rec.uploader != self.s().device {
            // A device that may read the blob knows it exists; anyone else,
            // a former reader that has been unpaired included, gets the
            // answer for a missing blob, as from blob.get (#145 L6).
            match self.is_reader(rid, &rec).await {
                Ok(true) => {}
                Ok(false) => return self.not_found(rid).await,
                Err(step) => return step,
            }
            return self
                .err(
                    rid,
                    ErrorCode::Forbidden,
                    "only the uploader may delete a blob",
                    None,
                )
                .await;
        }
        // Only doom it: the sweeper deletes the object once its upload URL
        // is dead, so a replayed URL cannot leave an object behind.
        let id = rec.id.clone();
        if let Some(Err(e)) = self.shared.bi(move |ix| ix.doom(&id)).await {
            return self.internal(rid, &e).await;
        }
        self.ok(rid, Empty {}).await
    }

    /// On `device.purge`: doom everything this device uploaded.
    pub(super) async fn purge_blobs(&mut self) -> Result<(), crate::mailbox::MailboxError> {
        let me = self.s().device.clone();
        self.shared
            .bi(move |ix| ix.doom_uploader(&me))
            .await
            .unwrap_or(Ok(0))
            .map(drop)
    }
}
