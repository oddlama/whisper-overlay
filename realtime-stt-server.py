#!/usr/bin/env python3

"""
A server for RealtimeSTT made to be used with whisper-overlay.
"""

import argparse
import json
import logging
import queue
import socket
import struct
import time
import sys
import threading

# Client audio chunks can be hundreds of KB once the capture buffer coalesces.
# 8 MiB is ~250s of 16 kHz s16le — anything larger is a desynced length prefix.
MAX_MESSAGE_BYTES = 8 * 1024 * 1024


def send_message(sock, message):
    message_str = json.dumps(message)
    message_bytes = message_str.encode("utf-8")
    message_length = len(message_bytes)
    sock.sendall(struct.pack("!I", message_length))
    sock.sendall(message_bytes)


def recv_exact(sock, n):
    """Read exactly n bytes. Returns None if the peer closes mid-frame."""
    chunks = []
    remaining = n
    while remaining > 0:
        chunk = sock.recv(remaining)
        if not chunk:
            return None
        chunks.append(chunk)
        remaining -= len(chunk)
    return chunks[0] if len(chunks) == 1 else b"".join(chunks)


def recv_message(sock):
    length_bytes = recv_exact(sock, 4)
    if not length_bytes:
        return None
    message_length = struct.unpack("!I", length_bytes)[0]
    is_audio = message_length & 0x80000000 != 0
    message_length &= ~0x80000000
    if message_length > MAX_MESSAGE_BYTES:
        raise ValueError(f"message length {message_length} exceeds {MAX_MESSAGE_BYTES}")
    message_bytes = recv_exact(sock, message_length)
    if message_bytes is None:
        return None
    if is_audio:
        return message_bytes
    return json.loads(message_bytes.decode("utf-8"))

class Client:
    def __init__(self, tag, conn):
        self.tag = tag
        self.conn = conn
        self.thread = threading.current_thread()
        self.mode = None
        self.is_true_client = False
        self.waiting = False
        self.flushing = False
        # Set once a "result" (or "flush_done") has gone out for this session,
        # so the recorder thread and the flush watchdog cannot both send one.
        self.result_sent = False
        self.session_text_parts = []
        self.session_segments = []
        self.queue = queue.Queue()

clients = {}
active_client = None
model_lock = threading.Lock()

def publish(obj, client=None):
    msg = json.dumps(obj)
    if client is None:
        for c in clients.values():
            if c.mode == "status":
                c.queue.put(msg)
    else:
        client.queue.put(msg)

def refresh_status(client=None):
    publish(dict(refresh_status=True), client=client)

def handle_client(conn, addr):
    global recorder
    global active_client
    tag = f"{addr[0]}:{addr[1]}"
    client = Client(tag, conn)
    clients[addr] = client

    try:
        logger.info(f'{tag} Connected to client')
        init = recv_message(conn)
        if not isinstance(init, dict) or "mode" not in init:
            # A bare TCP connect that closes without sending an init frame:
            # recv_message returns None (or raw bytes). hud-stt-heal's liveness
            # probe does exactly this every 30s, and subscripting it dumped a
            # TypeError traceback into the journal on every pass.
            logger.info(f'{tag} no init message, treating as a liveness probe')
            return
        logger.info(f'{tag} Client requested mode {init["mode"]}')
        client.mode = init["mode"]
        client.is_true_client = init["mode"] == "stream"

        if init["mode"] == "status":
            refresh_status(client) # refresh once after startup

            while True:
                message = json.loads(client.queue.get())

                if "refresh_status" in message and message["refresh_status"] == True:
                    n_clients = len(list(filter(lambda x: x.is_true_client, clients.values())))
                    n_waiting = len(list(filter(lambda x: x.is_true_client and x.waiting, clients.values())))
                    status = {
                        "clients": n_clients,
                        "waiting": n_waiting,
                    }
                    send_message(conn, status)
                    client.queue.task_done()
        else:
            logger.info(f'{tag} Acquiring lock')
            client.waiting = True
            refresh_status()
            send_message(conn, dict(status="waiting for lock"))

            with model_lock:
                active_client = client
                client.waiting = False
                client.flushing = False
                client.result_sent = False
                client.session_text_parts = []
                client.session_segments = []
                refresh_status()
                send_message(conn, dict(status="lock acquired"))
                recorder.start()

                def send_queue():
                    try:
                        while True:
                            message = client.queue.get()
                            if message is None:
                                return
                            send_message(conn, message)
                            client.queue.task_done()
                    except (OSError, ConnectionError):
                        logger.info(f"{tag} error in send queue: connection closed?")

                sender_thread = threading.Thread(target=send_queue)
                sender_thread.daemon = True
                sender_thread.start()

                try:
                    while True:
                        msg = recv_message(conn)
                        if msg is None:
                            break

                        if isinstance(msg, bytes):
                            recorder.feed_audio(msg)
                            continue

                        if "action" in msg and msg["action"] == "flush":
                            logger.info(f"{tag} flushing on client request")
                            client.flushing = True
                            # input some silence
                            for i in range(10):
                                recorder.feed_audio(bytes(1000))
                            recorder.stop()
                            logger.info(f"{tag} flushed")

                            # Local patch: the recorder thread only emits the
                            # final "result" if recorder.text() returns fresh
                            # text after the flush. When the speaker paused
                            # long enough for the last utterance to finalise
                            # *before* releasing the key, no new text arrives,
                            # so the client used to wait out its flush timeout
                            # and drop the whole session. Watch for that case
                            # and send the accumulated text ourselves.
                            def finalize(client=client, tag=tag):
                                deadline = time.monotonic() + 2.0
                                while time.monotonic() < deadline:
                                    if client.result_sent:
                                        return
                                    time.sleep(0.05)
                                if client.result_sent:
                                    return
                                client.result_sent = True
                                if client.session_text_parts:
                                    full_text = " ".join(client.session_text_parts)
                                    logger.info(f"{tag} flush watchdog sending result")
                                    client.queue.put(dict(kind="result", text=full_text, segments=client.session_segments))
                                else:
                                    logger.info(f"{tag} flush watchdog: nothing transcribed")
                                    client.queue.put(dict(kind="flush_done", text="", segments=[]))

                            threading.Thread(target=finalize, daemon=True).start()
                            continue
                        else:
                            logger.info(f"{tag} error in recv: invalid message: {msg}")
                            continue
                except (OSError, ConnectionError):
                    logger.info(f"{tag} error in recv: connection closed?")
                finally:
                    client.queue.put(None)
                    active_client = None
                    recorder.stop()
                    sender_thread.join()
    except Exception as e:
        import traceback
        traceback.print_exc()
        logger.error(f'{tag} Error handling client: {e}')
    finally:
        refresh_status()
        del clients[addr]
        conn.close()
        logger.info(f'{tag} Connection closed')

if __name__ == "__main__":
    logging.basicConfig(format="%(levelname)s %(message)s")
    logger = logging.getLogger("realtime-stt-server")
    logger.setLevel(logging.INFO)

    parser = argparse.ArgumentParser()
    parser.add_argument("--host", type=str, default='localhost',
        help="The host to listen on [default: 'localhost']")
    parser.add_argument("--port", type=int, default=7007,
        help="The port to listen on [default: 7007]")
    parser.add_argument("--device", type=str, default="cuda",
        help="Device to run the models on, defaults to cuda if available, else cpu [default: 'cuda']")
    parser.add_argument("--model", type=str, default="large-v3",
        help="Main model used to generate the final transcription [default: 'large-v3']")
    parser.add_argument("--model-realtime", type=str, default="base",
        help="Faster model used to generate live transcriptions [default: 'base']")
    parser.add_argument("--language", type=str, default="",
        help="Set the spoken language. Leave empty to auto-detect. [default: '']")
    parser.add_argument("--debug", action="store_true",
        help="Enable debug log output [default: unset]")

    args = parser.parse_args()
    if args.debug:
        logger.setLevel(logging.DEBUG)
        logging.getLogger().setLevel(logging.DEBUG)

    # FIXME: workaround until we can update RealtimeSTT to support device params
    if args.device == "cpu":
        import torch
        torch.cuda.is_available = lambda: False

    logger.info("Importing runtime")
    from RealtimeSTT import AudioToTextRecorder

    def text_detected(ts):
        text, segments = ts
        global active_client
        if active_client is not None:
            segments = [x._asdict() for x in segments]
            active_client.queue.put(dict(kind="realtime", text=text, segments=segments))

    recorder_ready = threading.Event()
    recorder_config = {
        'init_logging': False,
        # FIXME: once fixed upstream 'device': args.device,

        'use_microphone': False,
        'spinner': False,
        'model': args.model,
        'return_segments': True,
        'language': args.language,

        'silero_sensitivity': 0.4,
        'webrtc_sensitivity': 2,
        'post_speech_silence_duration': 0.7,
        'min_length_of_recording': 0.0,
        'min_gap_between_recordings': 0,

        'enable_realtime_transcription': True,
        'realtime_processing_pause': 0,
        'realtime_model_type': args.model_realtime,

        'on_realtime_transcription_stabilized': text_detected,
    }

    def recorder_thread():
        global recorder
        global active_client
        logger.info("Initializing RealtimeSTT...")
        recorder = AudioToTextRecorder(**recorder_config)
        logger.info("AudioToTextRecorder ready")
        recorder_ready.set()
        try:
            while not recorder.is_shut_down:
                text, segments = recorder.text()
                if text == "":
                    continue
                if active_client is not None:
                    seg_dicts = [x._asdict() for x in segments]
                    active_client.session_text_parts.append(text.strip())
                    active_client.session_segments.extend(seg_dicts)
                    
                    if getattr(active_client, "flushing", False):
                        if getattr(active_client, "result_sent", False):
                            continue
                        active_client.result_sent = True
                        full_text = " ".join(active_client.session_text_parts)
                        active_client.queue.put(dict(kind="result", text=full_text, segments=active_client.session_segments))
                    else:
                        # Local patch: this is a *finalised* utterance, not a live
                        # preview. Tagging it "realtime" made the overlay throw it
                        # away on the next preview, so the HUD only ever showed the
                        # sentence in progress. "utterance" lets the client commit
                        # it to the visible history.
                        active_client.queue.put(dict(kind="utterance", text=text, segments=seg_dicts))
        except (OSError, EOFError) as e:
            logger.info(f"recorder thread failed: {e}")
            return

    recorder_thread = threading.Thread(target=recorder_thread)
    recorder_thread.start()
    recorder_ready.wait()

    logger.info(f'Starting server on {args.host}:{args.port}')
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind((args.host, args.port))
        s.listen()
        logger.info(f'Server ready to accept connections')

        try:
            while True:
                # Accept incoming connection
                conn, addr = s.accept()
                conn.setblocking(True)

                # Create a new thread to handle the client
                client_thread = threading.Thread(target=handle_client, args=(conn, addr))
                client_thread.daemon = True # die with main thread
                client_thread.start()

                # Note: The main thread continues to accept new connections
        except KeyboardInterrupt:
            logger.info(f'Received shutdown request')

        for c in clients.values():
            try:
                c.conn.close()
            except (OSError, ConnectionError):
                pass
        try:
            s.close()
        except (OSError, ConnectionError):
            pass

        recorder.shutdown()

    logger.info('Server terminated')
