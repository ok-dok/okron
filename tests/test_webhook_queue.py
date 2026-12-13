import hmac
import http.client
import json
import stat
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import pytest

from okron import webhook_http, webhook_queue


def test_queue_persists_merges_and_recovers_without_replaying_claims(tmp_path):
    path = tmp_path / "events.sqlite3"
    queue = webhook_queue.WebhookQueue(path)
    assert queue.enqueue("beta", "b", {"value": 1})
    assert queue.enqueue("alpha", "a1", {"value": 2})
    assert queue.enqueue("alpha", "a2", {"value": 3})
    assert queue.enqueue("alpha", "a3", {"value": 4})
    assert not queue.enqueue("alpha", "a1", {"value": 99})
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert queue.pending_jobs() == ["beta", "alpha"]
    assert queue.claim("beta", merge=False) == [{"id": "b", "payload": {"value": 1}}]
    queue.release("beta", ["b"])
    assert queue.has_pending("beta")
    assert queue.claim("alpha", merge=False) == [{"id": "a1", "payload": {"value": 2}}]
    assert queue.claim("alpha", merge=False) == []
    queue.finish("alpha", ["a1"], "ok", "run-1")
    assert queue.claim("alpha", merge=True) == [
        {"id": "a2", "payload": {"value": 3}},
        {"id": "a3", "payload": {"value": 4}},
    ]

    restarted = webhook_queue.WebhookQueue(path)
    restarted.recover()
    assert restarted.pending_jobs() == ["beta"]
    assert restarted.claim("alpha", merge=True) == []
    assert not restarted.enqueue("alpha", "a2", {})
    recent = {row["id"]: row for row in restarted.recent("alpha")}
    assert recent["a1"]["status"] == "ok"
    assert recent["a1"]["run_id"] == "run-1"
    assert recent["a2"]["status"] == "interrupted"
    assert recent["a3"]["status"] == "interrupted"
    assert all("payload" not in row for row in recent.values())


def test_concurrent_deliveries_have_one_durable_winner(tmp_path):
    queue = webhook_queue.WebhookQueue(tmp_path / "events.sqlite3")
    with ThreadPoolExecutor(max_workers=8) as pool:
        outcomes = list(pool.map(lambda i: queue.enqueue("job", "same", {"i": i}), range(16)))

    first = queue.claim("job", merge=True)
    assert outcomes.count(True) == 1
    assert first == [{"id": "same", "payload": {"i": outcomes.index(True)}}]
    assert not queue.has_pending("job")


def test_concurrent_claims_cannot_start_two_batches_for_one_job(tmp_path):
    queue = webhook_queue.WebhookQueue(tmp_path / "events.sqlite3")
    queue.enqueue("job", "first", {})
    queue.enqueue("job", "second", {})

    with ThreadPoolExecutor(max_workers=4) as pool:
        batches = list(pool.map(lambda _: queue.claim("job", merge=False), range(4)))

    assert [batch for batch in batches if batch] == [[{"id": "first", "payload": {}}]]
    assert queue.has_pending("job")
    queue.finish("job", ["first"], "ok", "run-1")
    assert queue.claim("job", merge=False) == [{"id": "second", "payload": {}}]


def test_merge_bounds_claim_by_count_and_encoded_size(tmp_path):
    queue = webhook_queue.WebhookQueue(tmp_path / "events.sqlite3")
    for i in range(20):
        queue.enqueue("small", str(i), {})
    for i in range(4):
        queue.enqueue("large", str(i), {"data": "绿" * 10_916})
    first = queue.claim("small", merge=True)
    assert [event["id"] for event in first] == [str(i) for i in range(16)]
    claim = queue.claim("large", merge=True)
    assert claim == [{"id": "0", "payload": {"data": "绿" * 10_916}}]
    assert queue.has_pending("large")


def test_queue_capacity_preserves_duplicate_ack_and_frees_terminal_slot(tmp_path, monkeypatch):
    monkeypatch.setattr(webhook_queue, "MAX_ACTIVE_EVENTS", 1)
    queue = webhook_queue.WebhookQueue(tmp_path / "events.sqlite3")
    assert queue.enqueue("job", "first", {})
    assert queue.claim("job", merge=False)
    assert not queue.enqueue("job", "first", {})
    with pytest.raises(webhook_queue.QueueFull):
        queue.enqueue("other", "second", {})
    queue.finish("job", ["first"], "ok", "run-1")
    assert queue.enqueue("other", "second", {})


@pytest.fixture()
def listener(tmp_path):
    queue = webhook_queue.WebhookQueue(tmp_path / "events.sqlite3")
    server = webhook_http.make_server(
        ("127.0.0.1", 0), queue, b"test-webhook-key", lambda job: job in {"receiver", "other"},
    )
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
    thread.start()
    try:
        yield server.server_address, queue
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def _deliver(address, body=b'{"hello":"world"}', *, job="receiver", event_id="event_1",
             timestamp=None, path=None, sign_body=None, secret=b"test-webhook-key"):
    timestamp = str(int(time.time()) if timestamp is None else timestamp)
    signed = f"{timestamp}.{job}.{event_id}.".encode("ascii") + (body if sign_body is None else sign_body)
    signature = hmac.digest(secret, signed, "sha256").hex()
    conn = http.client.HTTPConnection(*address, timeout=2)
    try:
        conn.request("POST", path or f"/webhook/{job}", body, {
            "X-Okron-Id": event_id,
            "X-Okron-Timestamp": timestamp,
            "X-Okron-Signature": f"sha256={signature}",
        })
        response = conn.getresponse()
        return response.status, json.loads(response.read())
    finally:
        conn.close()


def test_ingress_authenticates_raw_body_target_and_id_then_deduplicates(listener):
    address, queue = listener
    assert _deliver(address) == (202, {"status": "queued"})
    assert _deliver(address) == (200, {"status": "duplicate"})
    assert _deliver(address, path="/webhook/other")[0] == 401
    assert _deliver(address, sign_body=b"{}")[0] == 401
    assert _deliver(address, secret=b"wrong")[0] == 401
    assert _deliver(address, timestamp=int(time.time()) - 301)[0] == 401
    assert queue.claim("receiver", merge=True) == [{"id": "event_1", "payload": {"hello": "world"}}]
    assert queue.claim("other", merge=True) == []


@pytest.mark.parametrize(("body", "status"), [
    (b"[]", 400), (b'{"bad": NaN}', 400), (b'{"bad": "\\ud800"}', 400), (b"x" * 32_769, 413),
])
def test_ingress_rejects_invalid_or_oversized_payloads(listener, body, status):
    address, queue = listener
    assert _deliver(address, body)[0] == status
    assert not queue.has_pending("receiver")


def test_ingress_rejects_invalid_event_id_and_unregistered_job(listener):
    address, queue = listener
    assert _deliver(address, event_id="a.b")[0] == 400
    assert _deliver(address, job="unknown")[0] == 404
    assert queue.pending_jobs() == []
