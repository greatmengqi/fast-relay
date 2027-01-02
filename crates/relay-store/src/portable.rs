//! SQL that reads the same on PostgreSQL and SQLite.
//!
//! [`impl_dialect!`] writes the portable half of a [`crate::dialect::Dialect`]
//! implementation; each backend appends the primitives whose SQL differs.

/// Clamps an unsigned value into a signed 64-bit column.
pub(crate) fn db(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Writes the portable half of a `Dialect` implementation.
///
/// * `for_update` is appended to selects that take row locks.
/// * `list` is a table expression exposing `$1` as rows with a `value` column.
/// * `bind_list` converts `&[String]` into the value bound to that parameter.
macro_rules! impl_dialect {
    (
        dialect = $dialect:ty,
        row = $row:ty,
        for_update = $for_update:literal,
        list = $list:literal,
        bind_list = $bind_list:path,
        specific = { $($specific:tt)* }
    ) => {
        use sqlx::Row as _;
        use $crate::portable::db;

        async fn timed<T>(
            limit: std::time::Duration,
            statement: impl Future<Output = Result<T, sqlx::Error>> + Send,
        ) -> Sql<T> {
            match tokio::time::timeout(limit, statement).await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) => Err(<$dialect>::classify(&error)),
                Err(_) => Err(DbError::read_timeout()),
            }
        }

        fn num(row: &$row, column: &str) -> Result<u64, sqlx::Error> {
            Ok(u64::try_from(row.try_get::<i64, _>(column)?).unwrap_or(0))
        }

        fn small(row: &$row, column: &str) -> Result<u32, sqlx::Error> {
            Ok(u32::try_from(row.try_get::<i64, _>(column)?).unwrap_or(u32::MAX))
        }

        fn opt_num(row: &$row, column: &str) -> Result<Option<u64>, sqlx::Error> {
            Ok(row
                .try_get::<Option<i64>, _>(column)?
                .map(|value| u64::try_from(value).unwrap_or(0)))
        }

        fn parsed<T>(
            row: &$row,
            column: &str,
            parse: impl FnOnce(&str) -> Option<T>,
        ) -> Result<T, sqlx::Error> {
            let raw: String = row.try_get(column)?;
            parse(&raw).ok_or_else(|| sqlx::Error::Decode(format!("invalid {column} {raw:?}").into()))
        }

        fn seat_of(row: &$row) -> Result<SeatView, sqlx::Error> {
            Ok(SeatView {
                endpoint_id: row.try_get("endpoint_id")?,
                route_epoch: opt_num(row, "route_epoch")?,
                generation: num(row, "generation")?,
                state: parsed(row, "state", SeatState::parse)?,
                joined_at_unix_ms: num(row, "joined_at_ms")?,
                host_public_key: row.try_get("host_public_key")?,
            })
        }

        fn lease_of(row: &$row) -> Result<LeaseRecord, sqlx::Error> {
            Ok(LeaseRecord {
                grant: LeaseGrant {
                    lease_id: row.try_get("lease_id")?,
                    kind: parsed(row, "kind", LeaseKind::parse)?,
                    endpoint_id: row.try_get("endpoint_id")?,
                    cell_id: row.try_get("cell_id")?,
                    subject: row.try_get("subject")?,
                    epoch: num(row, "epoch")?,
                    issued_at_unix_ms: num(row, "issued_at_ms")?,
                    expires_at_unix_ms: num(row, "expires_at_ms")?,
                },
                revoked_at_ms: opt_num(row, "revoked_at_ms")?,
            })
        }

        fn route_of(row: &$row) -> Result<RouteRecord, sqlx::Error> {
            let seat_state: Option<String> = row.try_get("seat_state")?;
            Ok(RouteRecord {
                endpoint_id: row.try_get("endpoint_id")?,
                cell_id: row.try_get("cell_id")?,
                epoch: num(row, "epoch")?,
                seat_state: seat_state.as_deref().and_then(SeatState::parse),
                host_public_key: row.try_get("host_public_key")?,
            })
        }

        fn membership_of_column(row: &$row, column: &str) -> Result<relay_proto::AdmissionMembership, sqlx::Error> {
            parsed(row, column, $crate::admission::decode)
        }
        fn invite_of(row: &$row) -> Result<crate::pairing::PairingInviteRecord, sqlx::Error> {
            Ok(crate::pairing::PairingInviteRecord {
                code_hash: row.try_get("code_hash")?,
                invite_id: row.try_get("invite_id")?,
                role: parsed(row, "role", relay_proto::DeviceRole::parse)?,
                endpoint_id: row.try_get("endpoint")?,
                pinned_pubkey: row.try_get("pinned_pubkey")?,
                label: row.try_get("label")?,
                created_at_ms: num(row, "created_at")?,
                expires_at_ms: num(row, "expires_at")?,
                used_at_ms: opt_num(row, "used_at")?,
            })
        }

        fn device_of(row: &$row) -> Result<crate::pairing::PairedDeviceRecord, sqlx::Error> {
            Ok(crate::pairing::PairedDeviceRecord {
                device_id: row.try_get("device_id")?,
                role: parsed(row, "role", relay_proto::DeviceRole::parse)?,
                endpoint_id: row.try_get("endpoint")?,
                label: row.try_get("label")?,
                pinned_host_pubkey: row.try_get("pinned_host_pubkey")?,
                current_ver: num(row, "current_ver")?,
                current_key_hash: row.try_get("current_key_hash")?,
                current_exp_ms: num(row, "current_exp")?,
                grace_ver: num(row, "grace_ver")?,
                grace_key_hash: row.try_get("grace_key_hash")?,
                grace_exp_ms: num(row, "grace_exp")?,
                last_rotated_at_ms: num(row, "last_rotated_at")?,
                created_at_ms: num(row, "created_at")?,
                last_seen_at_ms: num(row, "last_seen_at")?,
                revoked_at_ms: opt_num(row, "revoked_at")?,
            })
        }


        const ROUTE_SELECT: &str = "SELECT r.endpoint_id, r.cell_id, r.epoch, s.state AS seat_state, s.host_public_key
             FROM routes r
             LEFT JOIN seats s ON s.cell_id = r.cell_id AND s.endpoint_id = r.endpoint_id
                  AND s.fenced_at_ms IS NULL AND (s.route_epoch IS NULL OR s.route_epoch = r.epoch)";
        const SEAT_COLUMNS: &str =
            "endpoint_id, route_epoch, generation, state, joined_at_ms, host_public_key";
        const ACTIVE_LEASE: &str = "revoked_at_ms IS NULL AND expires_at_ms > ";

        impl Dialect for $dialect {
            fn ping(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT 1").execute(&mut **c).await.map(|_| ())
                })
            }

            fn touch_cell(&self, c: &mut Self::Conn, hb: &CellHeartbeat) -> impl Future<Output = Sql<Option<CellPulse>>> + Send {
                timed(self.limit(), async move {
                    let row = sqlx::query(
                        "UPDATE cells SET advertise_url = $2, internal_url = $3, capacity = $4, max_hosts = $5,
                            active_splices = $6, ready = $7,
                            incarnations_seen = incarnations_seen + CASE WHEN incarnation = $8 THEN 0 ELSE 1 END,
                            incarnation = $8, last_heartbeat_ms = $9, updated_at_ms = $9
                         WHERE cell_id = $1
                         RETURNING draining, drain_deadline_ms, drain_generation, seat_incarnation, seat_seq"
                    )
                    .bind(&hb.cell_id)
                    .bind(&hb.advertise_url)
                    .bind(&hb.internal_url)
                    .bind(i64::from(hb.capacity.get()))
                    .bind(i64::from(hb.max_hosts.get()))
                    .bind(i64::from(hb.active_splices))
                    .bind(hb.ready)
                    .bind(&hb.seats.incarnation)
                    .bind(db(hb.now_ms))
                    .fetch_optional(&mut **c)
                    .await?;
                    row.map(|row| {
                        let incarnation: Option<String> = row.try_get("seat_incarnation")?;
                        Ok(CellPulse {
                            draining: row.try_get("draining")?,
                            drain_deadline_ms: opt_num(&row, "drain_deadline_ms")?,
                            drain_generation: num(&row, "drain_generation")?,
                            seat_cursor: match incarnation {
                                Some(incarnation) => Some(SeatCursor { incarnation, seq: num(&row, "seat_seq")? }),
                                None => None,
                            },
                        })
                    })
                    .transpose()
                })
            }

            fn insert_cell(&self, c: &mut Self::Conn, hb: &CellHeartbeat) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "INSERT INTO cells (cell_id, advertise_url, internal_url, capacity, max_hosts, active_splices,
                            incarnation, incarnations_seen, ready, draining, drain_deadline_ms, admission,
                            last_heartbeat_ms, seat_incarnation, seat_seq, created_at_ms, updated_at_ms)
                         VALUES ($1, $2, $3, $4, $5, $6, '', 0, $7, FALSE, NULL, 'general', $8, NULL, 0, $8, $8)",
                    )
                    .bind(&hb.cell_id)
                    .bind(&hb.advertise_url)
                    .bind(&hb.internal_url)
                    .bind(i64::from(hb.capacity.get()))
                    .bind(i64::from(hb.max_hosts.get()))
                    .bind(i64::from(hb.active_splices))
                    .bind(hb.ready)
                    .bind(db(hb.now_ms))
                    .execute(&mut **c)
                    .await
                    .map(|_| ())
                })
            }

            fn cells(&self, c: &mut Self::Conn, only: Option<&str>) -> impl Future<Output = Sql<Vec<CellRecord>>> + Send {
                timed(self.limit(), async move {
                    let rows = sqlx::query(
                        "SELECT c.*, (SELECT count(*) FROM routes r WHERE r.cell_id = c.cell_id) AS assigned_routes
                         FROM cells c
                         WHERE CAST($1 AS TEXT) IS NULL OR c.cell_id = CAST($1 AS TEXT)
                         ORDER BY c.cell_id",
                    )
                    .bind(only)
                    .fetch_all(&mut **c)
                    .await?;
                    let seats = sqlx::query(
                        "SELECT cell_id, endpoint_id FROM seats
                         WHERE fenced_at_ms IS NULL AND (CAST($1 AS TEXT) IS NULL OR cell_id = CAST($1 AS TEXT))
                         ORDER BY cell_id, endpoint_id",
                    )
                    .bind(only)
                    .fetch_all(&mut **c)
                    .await?;
                    let mut endpoints: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
                    for seat in &seats {
                        endpoints
                            .entry(seat.try_get("cell_id")?)
                            .or_default()
                            .push(seat.try_get("endpoint_id")?);
                    }
                    rows.iter()
                        .map(|row| {
                            let cell_id: String = row.try_get("cell_id")?;
                            Ok(CellRecord {
                                endpoints: endpoints.remove(&cell_id).unwrap_or_default(),
                                cell_id,
                                advertise_url: row.try_get("advertise_url")?,
                                internal_url: row.try_get("internal_url")?,
                                capacity: small(row, "capacity")?,
                                max_hosts: small(row, "max_hosts")?,
                                active_splices: small(row, "active_splices")?,
                                incarnation: row.try_get("incarnation")?,
                                incarnations_seen: num(row, "incarnations_seen")?,
                                ready: row.try_get("ready")?,
                                draining: row.try_get("draining")?,
                                drain_deadline_ms: opt_num(row, "drain_deadline_ms")?,
                                drain_generation: num(row, "drain_generation")?,
                                admission: parsed(row, "admission", CellAdmissionState::parse)?,
                                last_heartbeat_ms: num(row, "last_heartbeat_ms")?,
                                assigned_routes: small(row, "assigned_routes")?,
                            })
                        })
                        .collect()
                })
            }

            fn cell_admissions(&self, c: &mut Self::Conn, lock: bool) -> impl Future<Output = Sql<Vec<(String, CellAdmissionState)>>> + Send {
                timed(self.limit(), async move {
                    let sql = if lock {
                        concat!("SELECT cell_id, admission FROM cells ORDER BY cell_id", $for_update)
                    } else {
                        "SELECT cell_id, admission FROM cells ORDER BY cell_id"
                    };
                    sqlx::query(sql)
                        .fetch_all(&mut **c)
                        .await?
                        .iter()
                        .map(|row| Ok((row.try_get("cell_id")?, parsed(row, "admission", CellAdmissionState::parse)?)))
                        .collect()
                })
            }

            fn set_drain(&self, c: &mut Self::Conn, cell_id: &str, draining: bool, deadline_ms: Option<u64>, now_ms: u64) -> impl Future<Output = Sql<Option<u64>>> + Send {
                timed(self.limit(), async move {
                    // Every decision, a repeated one included, is a new generation, and
                    // the statement that records it also reports which one it became.
                    let row = sqlx::query(
                        "UPDATE cells SET draining = $2, drain_deadline_ms = $3, drain_generation = drain_generation + 1,
                            updated_at_ms = $4
                         WHERE cell_id = $1
                         RETURNING drain_generation",
                    )
                    .bind(cell_id)
                    .bind(draining)
                    .bind(deadline_ms.map(db))
                    .bind(db(now_ms))
                    .fetch_optional(&mut **c)
                    .await?;
                    row.map(|row| num(&row, "drain_generation")).transpose()
                })
            }

            fn set_seat_cursor(&self, c: &mut Self::Conn, cell_id: &str, cursor: &SeatCursor) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("UPDATE cells SET seat_incarnation = $2, seat_seq = $3 WHERE cell_id = $1")
                        .bind(cell_id)
                        .bind(&cursor.incarnation)
                        .bind(db(cursor.seq))
                        .execute(&mut **c)
                        .await
                        .map(|_| ())
                })
            }

            fn seats_of_cell(&self, c: &mut Self::Conn, cell_id: &str, endpoints: Option<&[String]>) -> impl Future<Output = Sql<Vec<SeatView>>> + Send {
                timed(self.limit(), async move {
                    let rows = match endpoints {
                        Some(endpoints) => {
                            sqlx::query(concat!(
                                "SELECT endpoint_id, route_epoch, generation, state, joined_at_ms, host_public_key
                                 FROM seats WHERE cell_id = $2 AND endpoint_id IN (SELECT value FROM ", $list, ")
                                 ORDER BY endpoint_id"
                            ))
                            .bind($bind_list(endpoints))
                            .bind(cell_id)
                            .fetch_all(&mut **c)
                            .await?
                        }
                        None => {
                            sqlx::query(sqlx::AssertSqlSafe(format!(
                                "SELECT {SEAT_COLUMNS} FROM seats WHERE cell_id = $1 ORDER BY endpoint_id"
                            )))
                            .bind(cell_id)
                            .fetch_all(&mut **c)
                            .await?
                        }
                    };
                    rows.iter().map(seat_of).collect()
                })
            }

            fn seats_of_endpoints(&self, c: &mut Self::Conn, endpoints: &[String]) -> impl Future<Output = Sql<Vec<(String, SeatView)>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(concat!(
                        "SELECT cell_id, endpoint_id, route_epoch, generation, state, joined_at_ms, host_public_key
                         FROM seats WHERE fenced_at_ms IS NULL AND endpoint_id IN (SELECT value FROM ", $list, ")
                         ORDER BY endpoint_id, cell_id"
                    ))
                    .bind($bind_list(endpoints))
                    .fetch_all(&mut **c)
                    .await?
                    .iter()
                    .map(|row| Ok((row.try_get("cell_id")?, seat_of(row)?)))
                    .collect()
                })
            }

            fn fenced_seats(&self, c: &mut Self::Conn, cell_id: &str) -> impl Future<Output = Sql<Vec<FencedSeat>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "SELECT endpoint_id, generation FROM seats
                         WHERE cell_id = $1 AND fenced_at_ms IS NOT NULL ORDER BY endpoint_id",
                    )
                    .bind(cell_id)
                    .fetch_all(&mut **c)
                    .await?
                    .iter()
                    .map(|row| Ok(FencedSeat { endpoint_id: row.try_get("endpoint_id")?, generation: num(row, "generation")? }))
                    .collect()
                })
            }

            fn routes(&self, c: &mut Self::Conn, endpoints: Option<&[String]>) -> impl Future<Output = Sql<Vec<RouteRecord>>> + Send {
                timed(self.limit(), async move {
                    let rows = match endpoints {
                        Some(endpoints) => {
                            sqlx::query(sqlx::AssertSqlSafe(format!(
                                concat!("{} WHERE r.endpoint_id IN (SELECT value FROM ", $list, ") ORDER BY r.endpoint_id"),
                                ROUTE_SELECT
                            )))
                            .bind($bind_list(endpoints))
                            .fetch_all(&mut **c)
                            .await?
                        }
                        None => {
                            sqlx::query(sqlx::AssertSqlSafe(format!("{ROUTE_SELECT} ORDER BY r.endpoint_id")))
                                .fetch_all(&mut **c)
                                .await?
                        }
                    };
                    rows.iter().map(route_of).collect()
                })
            }

            fn placement(&self, c: &mut Self::Conn, endpoint_id: &str) -> impl Future<Output = Sql<Option<PlacementRow>>> + Send {
                timed(self.limit(), async move {
                    let row = sqlx::query(
                        "SELECT r.cell_id, r.epoch, c.advertise_url, c.ready, c.draining, c.last_heartbeat_ms,
                                s.state AS seat_state
                         FROM routes r
                         LEFT JOIN cells c ON c.cell_id = r.cell_id
                         LEFT JOIN seats s ON s.cell_id = r.cell_id AND s.endpoint_id = r.endpoint_id
                              AND s.fenced_at_ms IS NULL AND (s.route_epoch IS NULL OR s.route_epoch = r.epoch)
                         WHERE r.endpoint_id = $1",
                    )
                    .bind(endpoint_id)
                    .fetch_optional(&mut **c)
                    .await?;
                    row.map(|row| {
                        let advertise_url: Option<String> = row.try_get("advertise_url")?;
                        let seat_state: Option<String> = row.try_get("seat_state")?;
                        Ok(PlacementRow {
                            cell_id: row.try_get("cell_id")?,
                            epoch: num(&row, "epoch")?,
                            cell: match advertise_url {
                                Some(advertise_url) => Some(PlacementCell {
                                    advertise_url,
                                    ready: row.try_get("ready")?,
                                    draining: row.try_get("draining")?,
                                    last_heartbeat_ms: num(&row, "last_heartbeat_ms")?,
                                }),
                                None => None,
                            },
                            seat_state: seat_state.as_deref().and_then(SeatState::parse),
                        })
                    })
                    .transpose()
                })
            }

            fn candidates(&self, c: &mut Self::Conn, healthy_after_ms: u64) -> impl Future<Output = Sql<Vec<Candidate>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "SELECT c.cell_id, c.advertise_url, c.admission, c.capacity, c.max_hosts, c.active_splices,
                                (SELECT count(*) FROM routes r WHERE r.cell_id = c.cell_id) AS assigned_routes
                         FROM cells c
                         WHERE c.ready AND NOT c.draining AND c.last_heartbeat_ms > 0 AND c.last_heartbeat_ms >= $1
                         ORDER BY c.cell_id",
                    )
                    .bind(db(healthy_after_ms))
                    .fetch_all(&mut **c)
                    .await?
                    .iter()
                    .map(|row| {
                        Ok(Candidate {
                            cell_id: row.try_get("cell_id")?,
                            advertise_url: row.try_get("advertise_url")?,
                            admission: parsed(row, "admission", CellAdmissionState::parse)?,
                            capacity: small(row, "capacity")?,
                            max_hosts: small(row, "max_hosts")?,
                            active_splices: small(row, "active_splices")?,
                            assigned_routes: small(row, "assigned_routes")?,
                        })
                    })
                    .collect()
                })
            }

            fn insert_lease(&self, c: &mut Self::Conn, grant: &LeaseGrant) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "INSERT INTO leases (lease_id, kind, endpoint_id, cell_id, subject, epoch, issued_at_ms, expires_at_ms, revoked_at_ms)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL)",
                    )
                    .bind(&grant.lease_id)
                    .bind(grant.kind.as_str())
                    .bind(&grant.endpoint_id)
                    .bind(&grant.cell_id)
                    .bind(&grant.subject)
                    .bind(db(grant.epoch))
                    .bind(db(grant.issued_at_unix_ms))
                    .bind(db(grant.expires_at_unix_ms))
                    .execute(&mut **c)
                    .await
                    .map(|_| ())
                })
            }

            fn lease(&self, c: &mut Self::Conn, lease_id: &str) -> impl Future<Output = Sql<Option<LeaseRecord>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT * FROM leases WHERE lease_id = $1")
                        .bind(lease_id)
                        .fetch_optional(&mut **c)
                        .await?
                        .as_ref()
                        .map(lease_of)
                        .transpose()
                })
            }

            fn revoke_lease(&self, c: &mut Self::Conn, lease_id: &str, reason: &str, now_ms: u64) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE leases SET revoked_at_ms = $2 WHERE lease_id = $1 AND revoked_at_ms IS NULL AND expires_at_ms > $2",
                    )
                    .bind(lease_id)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                    sqlx::query("INSERT INTO revocations (lease_id, endpoint_id, reason, revoked_at_ms) VALUES ($1, NULL, $2, $3)")
                        .bind(lease_id)
                        .bind(reason)
                        .bind(db(now_ms))
                        .execute(&mut **c)
                        .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn revoke_endpoint(&self, c: &mut Self::Conn, endpoint_id: &str, reason: &str, now_ms: u64) -> impl Future<Output = Sql<u64>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE leases SET revoked_at_ms = $2 WHERE endpoint_id = $1 AND revoked_at_ms IS NULL AND expires_at_ms > $2",
                    )
                    .bind(endpoint_id)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                    sqlx::query("INSERT INTO revocations (lease_id, endpoint_id, reason, revoked_at_ms) VALUES (NULL, $1, $2, $3)")
                        .bind(endpoint_id)
                        .bind(reason)
                        .bind(db(now_ms))
                        .execute(&mut **c)
                        .await?;
                    Ok(done.rows_affected())
                })
            }

            fn count_leases(&self, c: &mut Self::Conn, kind: LeaseKind, cell_id: Option<&str>, now_ms: u64) -> impl Future<Output = Sql<u64>> + Send {
                timed(self.limit(), async move {
                    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                        "SELECT count(*) AS n FROM leases
                         WHERE kind = $1 AND {ACTIVE_LEASE}$2 AND (CAST($3 AS TEXT) IS NULL OR cell_id = CAST($3 AS TEXT))"
                    )))
                    .bind(kind.as_str())
                    .bind(db(now_ms))
                    .bind(cell_id)
                    .fetch_one(&mut **c)
                    .await?;
                    num(&row, "n")
                })
            }

            fn active_leases(&self, c: &mut Self::Conn, now_ms: u64, limit: u32) -> impl Future<Output = Sql<Vec<LeaseRecord>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "SELECT * FROM leases WHERE {ACTIVE_LEASE}$1 ORDER BY issued_at_ms, lease_id LIMIT $2"
                    )))
                    .bind(db(now_ms))
                    .bind(i64::from(limit))
                    .fetch_all(&mut **c)
                    .await?
                    .iter()
                    .map(lease_of)
                    .collect()
                })
            }

            fn count_revocations(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<u64>> + Send {
                timed(self.limit(), async move {
                    let row = sqlx::query("SELECT count(*) AS n FROM revocations").fetch_one(&mut **c).await?;
                    num(&row, "n")
                })
            }

            fn revoke_token(&self, c: &mut Self::Conn, jti: &str, reason: &str, expires_at_ms: u64, now_ms: u64) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "INSERT INTO revoked_tokens (jti, reason, revoked_at_ms, expires_at_ms) VALUES ($1, $2, $3, $4)
                         ON CONFLICT (jti) DO NOTHING",
                    )
                    .bind(jti)
                    .bind(reason)
                    .bind(db(now_ms))
                    .bind(db(expires_at_ms))
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn token_revoked(&self, c: &mut Self::Conn, jti: &str) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    Ok(sqlx::query("SELECT 1 AS hit FROM revoked_tokens WHERE jti = $1")
                        .bind(jti)
                        .fetch_optional(&mut **c)
                        .await?
                        .is_some())
                })
            }

            fn selector(&self, c: &mut Self::Conn, lock: bool) -> impl Future<Output = Sql<Option<Selector>>> + Send {
                timed(self.limit(), async move {
                    let sql = if lock {
                        concat!("SELECT * FROM admission_selector WHERE selector_id = 'general'", $for_update)
                    } else {
                        "SELECT * FROM admission_selector WHERE selector_id = 'general'"
                    };
                    sqlx::query(sql)
                        .fetch_optional(&mut **c)
                        .await?
                        .map(|row| {
                            Ok(Selector {
                                generation: num(&row, "generation")?,
                                attempt_id: row.try_get("attempt_id")?,
                                membership: membership_of_column(&row, "membership_json")?,
                            })
                        })
                        .transpose()
                })
            }

            fn write_selector(&self, c: &mut Self::Conn, selector: &Selector, expected_generation: Option<u64>, now_ms: u64) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let membership = $crate::admission::encode(&selector.membership);
                    let done = match expected_generation {
                        Some(expected) => {
                            sqlx::query(
                                "UPDATE admission_selector SET generation = $1, attempt_id = $2, membership_json = $3, updated_at_ms = $4
                                 WHERE selector_id = 'general' AND generation = $5",
                            )
                            .bind(db(selector.generation))
                            .bind(selector.attempt_id.as_deref())
                            .bind(membership)
                            .bind(db(now_ms))
                            .bind(db(expected))
                            .execute(&mut **c)
                            .await?
                        }
                        None => {
                            sqlx::query(
                                "INSERT INTO admission_selector (selector_id, generation, attempt_id, membership_json, updated_at_ms)
                                 VALUES ('general', $1, $2, $3, $4) ON CONFLICT (selector_id) DO NOTHING",
                            )
                            .bind(db(selector.generation))
                            .bind(selector.attempt_id.as_deref())
                            .bind(membership)
                            .bind(db(now_ms))
                            .execute(&mut **c)
                            .await?
                        }
                    };
                    Ok(done.rows_affected() > 0)
                })
            }

            fn intent(&self, c: &mut Self::Conn, attempt_id: &str) -> impl Future<Output = Sql<Option<StoredIntent>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(concat!("SELECT * FROM admission_intents WHERE attempt_id = $1", $for_update))
                        .bind(attempt_id)
                        .fetch_optional(&mut **c)
                        .await?
                        .map(|row| {
                            let committed: Option<i64> = row.try_get("committed_at_ms")?;
                            Ok(StoredIntent {
                                intent: Intent {
                                    attempt_id: row.try_get("attempt_id")?,
                                    expected_generation: num(&row, "expected_generation")?,
                                    previous_membership: membership_of_column(&row, "previous_membership_json")?,
                                    membership: membership_of_column(&row, "membership_json")?,
                                    adds_cells: row.try_get("adds_cells")?,
                                },
                                committed: committed.is_some(),
                            })
                        })
                        .transpose()
                })
            }

            fn insert_intent(&self, c: &mut Self::Conn, intent: &Intent, committed: bool, now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "INSERT INTO admission_intents (attempt_id, expected_generation, previous_membership_json,
                            membership_json, adds_cells, created_at_ms, committed_at_ms)
                         VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    )
                    .bind(&intent.attempt_id)
                    .bind(db(intent.expected_generation))
                    .bind($crate::admission::encode(&intent.previous_membership))
                    .bind($crate::admission::encode(&intent.membership))
                    .bind(intent.adds_cells)
                    .bind(db(now_ms))
                    .bind(committed.then(|| db(now_ms)))
                    .execute(&mut **c)
                    .await
                    .map(|_| ())
                })
            }

            fn commit_intent(&self, c: &mut Self::Conn, attempt_id: &str, now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("UPDATE admission_intents SET committed_at_ms = $2 WHERE attempt_id = $1")
                        .bind(attempt_id)
                        .bind(db(now_ms))
                        .execute(&mut **c)
                        .await
                        .map(|_| ())
                })
            }

            fn insert_invite(&self, c: &mut Self::Conn, invite: &crate::pairing::PairingInviteRecord) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "INSERT INTO pairing_invites (code_hash, invite_id, role, endpoint, pinned_pubkey,
                            label, created_at, expires_at, used_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                    )
                    .bind(&invite.code_hash)
                    .bind(&invite.invite_id)
                    .bind(invite.role.as_str())
                    .bind(&invite.endpoint_id)
                    .bind(invite.pinned_pubkey.as_deref())
                    .bind(invite.label.as_deref())
                    .bind(db(invite.created_at_ms))
                    .bind(db(invite.expires_at_ms))
                    .bind(invite.used_at_ms.map(db))
                    .execute(&mut **c)
                    .await
                    .map(|_| ())
                })
            }

            fn invites(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<Vec<crate::pairing::PairingInviteRecord>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT * FROM pairing_invites ORDER BY created_at DESC, invite_id ASC")
                        .fetch_all(&mut **c)
                        .await?
                        .iter()
                        .map(invite_of)
                        .collect()
                })
            }

            fn redeem_invite(&self, c: &mut Self::Conn, code_hash: &str, now_ms: u64) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE pairing_invites SET used_at = $2
                         WHERE code_hash = $1 AND used_at IS NULL AND expires_at > $2",
                    )
                    .bind(code_hash)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn invite(&self, c: &mut Self::Conn, code_hash: &str) -> impl Future<Output = Sql<Option<crate::pairing::PairingInviteRecord>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT * FROM pairing_invites WHERE code_hash = $1")
                        .bind(code_hash)
                        .fetch_optional(&mut **c)
                        .await?
                        .as_ref()
                        .map(invite_of)
                        .transpose()
                })
            }

            fn endpoint_pin(&self, c: &mut Self::Conn, endpoint: &str) -> impl Future<Output = Sql<Option<String>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT host_pubkey FROM endpoint_hosts WHERE endpoint = $1")
                        .bind(endpoint)
                        .fetch_optional(&mut **c)
                        .await?
                        .map(|row| row.try_get("host_pubkey"))
                        .transpose()
                })
            }

            fn pin_host(&self, c: &mut Self::Conn, endpoint: &str, host_pubkey: &str) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "INSERT INTO endpoint_hosts (endpoint, host_pubkey) VALUES ($1, $2)
                         ON CONFLICT (endpoint) DO UPDATE SET host_pubkey = excluded.host_pubkey
                         WHERE endpoint_hosts.host_pubkey = excluded.host_pubkey",
                    )
                    .bind(endpoint)
                    .bind(host_pubkey)
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn insert_device(&self, c: &mut Self::Conn, device: &crate::pairing::PairedDeviceRecord) -> impl Future<Output = Sql<()>> + Send {
                timed(self.limit(), async move {
                    sqlx::query(
                        "INSERT INTO paired_devices (device_id, role, endpoint, label, pinned_host_pubkey,
                            current_ver, current_key_hash, current_exp, grace_ver, grace_key_hash, grace_exp,
                            last_rotated_at, created_at, last_seen_at, revoked_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
                    )
                    .bind(&device.device_id)
                    .bind(device.role.as_str())
                    .bind(&device.endpoint_id)
                    .bind(device.label.as_deref())
                    .bind(device.pinned_host_pubkey.as_deref())
                    .bind(db(device.current_ver))
                    .bind(&device.current_key_hash)
                    .bind(db(device.current_exp_ms))
                    .bind(db(device.grace_ver))
                    .bind(device.grace_key_hash.as_deref())
                    .bind(db(device.grace_exp_ms))
                    .bind(db(device.last_rotated_at_ms))
                    .bind(db(device.created_at_ms))
                    .bind(db(device.last_seen_at_ms))
                    .bind(device.revoked_at_ms.map(db))
                    .execute(&mut **c)
                    .await
                    .map(|_| ())
                })
            }

            fn device(&self, c: &mut Self::Conn, device_id: &str) -> impl Future<Output = Sql<Option<crate::pairing::PairedDeviceRecord>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT * FROM paired_devices WHERE device_id = $1")
                        .bind(device_id)
                        .fetch_optional(&mut **c)
                        .await?
                        .as_ref()
                        .map(device_of)
                        .transpose()
                })
            }

            fn devices(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<Vec<crate::pairing::PairedDeviceRecord>>> + Send {
                timed(self.limit(), async move {
                    sqlx::query("SELECT * FROM paired_devices ORDER BY created_at DESC, device_id ASC")
                        .fetch_all(&mut **c)
                        .await?
                        .iter()
                        .map(device_of)
                        .collect()
                })
            }

            fn rotate_current(
                &self,
                c: &mut Self::Conn,
                device_id: &str,
                presented_hash: &str,
                new_hash: &str,
                new_exp_ms: u64,
                grace_exp_ms: u64,
                now_ms: u64,
                threshold_ms: u64,
            ) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE paired_devices
                         SET grace_ver = current_ver, grace_key_hash = current_key_hash, grace_exp = $5,
                             current_ver = current_ver + 1, current_key_hash = $3, current_exp = $4,
                             last_rotated_at = $6, last_seen_at = $6
                         WHERE device_id = $1 AND revoked_at IS NULL AND current_key_hash = $2
                           AND current_exp > $6 AND last_rotated_at <= $7",
                    )
                    .bind(device_id)
                    .bind(presented_hash)
                    .bind(new_hash)
                    .bind(db(new_exp_ms))
                    .bind(db(grace_exp_ms))
                    .bind(db(now_ms))
                    .bind(db(threshold_ms))
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn recover_grace(
                &self,
                c: &mut Self::Conn,
                device_id: &str,
                presented_hash: &str,
                new_hash: &str,
                new_exp_ms: u64,
                now_ms: u64,
            ) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE paired_devices
                         SET current_ver = current_ver + 1, current_key_hash = $3, current_exp = $4,
                             last_rotated_at = $5, last_seen_at = $5
                         WHERE device_id = $1 AND revoked_at IS NULL AND grace_key_hash = $2
                           AND grace_exp > $5",
                    )
                    .bind(device_id)
                    .bind(presented_hash)
                    .bind(new_hash)
                    .bind(db(new_exp_ms))
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn touch_current(
                &self,
                c: &mut Self::Conn,
                device_id: &str,
                presented_hash: &str,
                now_ms: u64,
            ) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE paired_devices SET last_seen_at = $3
                         WHERE device_id = $1 AND revoked_at IS NULL AND current_key_hash = $2
                           AND current_exp > $3",
                    )
                    .bind(device_id)
                    .bind(presented_hash)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            fn revoke_device(&self, c: &mut Self::Conn, device_id: &str, now_ms: u64) -> impl Future<Output = Sql<bool>> + Send {
                timed(self.limit(), async move {
                    let done = sqlx::query(
                        "UPDATE paired_devices SET revoked_at = $2
                         WHERE device_id = $1 AND revoked_at IS NULL",
                    )
                    .bind(device_id)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                    Ok(done.rows_affected() > 0)
                })
            }

            $($specific)*
        }
    };
}

pub(crate) use impl_dialect;
