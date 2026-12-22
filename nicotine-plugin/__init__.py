"""Bridge between Nicotine+ and the Encore music player.

Speaks one JSON object per line over a Unix socket in Nicotine+'s data folder.

Encore sends:   {"op": "search", "id": n, "text": "..."}   {"op": "forget", "id": n}
                {"op": "download", "user", "path", "size", "attrs", "folder"?, "quiet"?}
                {"op": "cancel", "user", "path"}
We send:        {"ev": "status", "version": n, "online": bool}
                {"ev": "files", "id": n, "user", "free", "speed", "queue", "files": [[path, size, attrs], ...]}
                {"ev": "transfer", "user", "path", "status", "done", "size", "speed", "queue"}
                {"ev": "finished", "user", "path", "file"}

Nicotine+ is only ever touched from its main thread; sockets live on their own.
"""

import json
import os
import queue
import socket
import threading
import time

from pynicotine.config import config
from pynicotine.core import core
from pynicotine.events import events
from pynicotine.logfacility import log
from pynicotine.pluginsystem import BasePlugin
from pynicotine.slskmessages import FileSearch
from pynicotine.slskmessages import UserStatus
from pynicotine.slskmessages import increment_token
from pynicotine.transfers import TransferStatus

AUDIO = (".flac", ".mp3", ".m4a", ".aac", ".ogg", ".opus", ".wav", ".aif", ".aiff", ".wma", ".ape", ".wv", ".alac")
FILES_PER_USER = 60
VERSION = 2


def on_main_thread(function, *args):
    """Run something on Nicotine+'s main thread. An error that escaped there would quit Nicotine+."""

    def run():
        try:
            function(*args)
        except Exception as error:  # pylint: disable=broad-except
            log.add("Encore plugin: %r", error)

    events.invoke_main_thread(run)


class Client:
    """One connected Encore. Writes go through a queue so a slow reader never blocks Nicotine+."""

    def __init__(self, plugin, sock):
        self.plugin = plugin
        self.sock = sock
        self.outbox = queue.Queue(maxsize=5000)
        threading.Thread(target=self.write, name="EncoreWrite", daemon=True).start()
        threading.Thread(target=self.read, name="EncoreRead", daemon=True).start()

    def send(self, message):
        try:
            self.outbox.put_nowait(message)
        except queue.Full:
            self.close()

    def write(self):
        while True:
            message = self.outbox.get()
            if message is None:
                return
            try:
                self.sock.sendall(json.dumps(message).encode("utf-8", "surrogatepass") + b"\n")
            except OSError:
                return

    def read(self):
        try:
            with self.sock.makefile("rb") as stream:
                for line in stream:
                    try:
                        message = json.loads(line)
                    except ValueError:
                        continue
                    on_main_thread(self.plugin.handle, self, message)
        except OSError:
            pass
        on_main_thread(self.plugin.drop, self)

    def close(self):
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.sock.close()
        try:
            self.outbox.put_nowait(None)
        except queue.Full:
            pass


class Plugin(BasePlugin):

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.clients = []
        self.searches = {}   # Soulseek token -> (client, Encore's search id)
        self.ours = set()    # (user, path) downloads Encore asked for
        self.quiet = set()   # The ones fetched ahead of time: no pop-ups, no list entries
        self.notify = None   # Nicotine+'s own notification function while ours stands in
        self.last_sent = {}  # (user, path) -> time of the last progress message
        self.server = None
        self.socket_path = os.path.join(config.data_folder_path, "encore.sock")

    # Start and stop #

    def loaded_notification(self):

        try:
            os.unlink(self.socket_path)
        except FileNotFoundError:
            pass

        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old_mask = os.umask(0o177)  # Only our own user may connect
        try:
            self.server.bind(self.socket_path)
        finally:
            os.umask(old_mask)
        self.server.listen(4)
        threading.Thread(target=self.accept, args=(self.server,), name="EncoreAccept", daemon=True).start()

        # Encore's searches are deliberately not registered with Nicotine+, which would open a tab for
        # each. Nicotine+ then blanks the token of results it doesn't know, so we have to look first.
        events._callbacks["file-search-response"].insert(0, self.on_files)
        events.connect("update-download", self.on_transfer)
        events.connect("abort-download", self.on_abort)
        events.connect("server-login", self.on_status)
        events.connect("server-disconnect", self.on_status)

        # Dozens of songs nobody asked for by hand should not each announce themselves
        notifications = type(core.notifications)
        self.notify = original = notifications.show_download_notification
        quiet = self.quiet

        def show_download_notification(this, message, *args, **kwargs):
            if "encore-stash" in message or any(path.rsplit("\\", 1)[-1] in message for _user, path in quiet):
                return
            original(this, message, *args, **kwargs)

        notifications.show_download_notification = show_download_notification

    def disable(self):

        if self.notify is not None:
            type(core.notifications).show_download_notification = self.notify
            self.notify = None

        server, self.server = self.server, None

        if server is not None:
            try:
                server.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            server.close()
            try:
                os.unlink(self.socket_path)
            except OSError:
                pass

        for client in self.clients[:]:
            self.drop(client)

    def accept(self, server):
        while True:
            try:
                sock, _address = server.accept()
            except OSError:
                return
            on_main_thread(self.add, sock)

    # Main thread from here on #

    def add(self, sock):
        if self.server is None:
            sock.close()
            return
        client = Client(self, sock)
        self.clients.append(client)
        client.send(self.status())

    def drop(self, client):
        if client not in self.clients:
            return
        self.clients.remove(client)
        client.close()
        for token in [t for t, (owner, _) in self.searches.items() if owner is client]:
            self.forget(token)

    def tell(self, message):
        for client in self.clients:
            client.send(message)

    def handle(self, client, message):

        if client not in self.clients or not isinstance(message, dict):
            return

        operation = message.get("op")

        if operation == "search":
            self.search(client, message["id"], str(message["text"]))

        elif operation == "forget":
            for token in [t for t, owner in self.searches.items() if owner == (client, message["id"])]:
                self.forget(token)

        elif operation == "download":
            self.download(str(message["user"]), str(message["path"]), int(message["size"]), message.get("attrs"),
                          message.get("folder"), bool(message.get("quiet")))

        elif operation == "cancel":
            transfer = self.transfer(str(message["user"]), str(message["path"]))
            if transfer is not None and self.key(transfer) in self.ours:
                self.ours.discard(self.key(transfer))
                core.downloads.clear_downloads([transfer])

    @staticmethod
    def key(transfer):
        return transfer.username, transfer.virtual_path

    @staticmethod
    def transfer(user, path):
        return core.downloads.transfers.get(user + path)

    @staticmethod
    def status():
        return {"ev": "status", "version": VERSION, "online": core.users.login_status != UserStatus.OFFLINE}

    def on_status(self, *_args):
        # Let Nicotine+ finish updating itself first
        on_main_thread(lambda: self.tell(self.status()))

    def search(self, client, search_id, text):
        core.search.token = token = increment_token(core.search.token)
        _term, transmitted, _included, _excluded = core.search.sanitize_search_term(text)
        if not transmitted:
            return
        self.searches[token] = (client, search_id)
        core.search.add_allowed_token(token)
        core.send_message_to_server(FileSearch(token, transmitted))

    def forget(self, token):
        self.searches.pop(token, None)
        core.search.remove_allowed_token(token)

    def on_files(self, msg):

        owner = self.searches.get(msg.token)

        if owner is None or not msg.list:
            return

        address = msg.addr[0] if msg.addr else None

        if core.network_filter.is_user_ignored(msg.username):
            return

        if address and core.network_filter.is_user_ip_ignored(msg.username, address):
            return

        files = [
            [path, size, {str(k): v for k, v in (attrs or {}).items()}]
            for _code, path, size, _ext, attrs in msg.list if path.lower().endswith(AUDIO)
        ][:FILES_PER_USER]

        if files:
            client, search_id = owner
            client.send({
                "ev": "files", "id": search_id, "user": msg.username, "free": bool(msg.freeulslots),
                "speed": msg.ulspeed or 0, "queue": msg.inqueue or 0, "files": files
            })

    def download(self, user, path, size, attrs, folder=None, quiet=False):

        attributes = {int(k): int(v) for k, v in (attrs or {}).items()}
        self.ours.add((user, path))
        (self.quiet.add if quiet else self.quiet.discard)((user, path))
        transfer = self.transfer(user, path)

        if transfer is not None and transfer.status == TransferStatus.FINISHED:
            # Listed as finished from an earlier time, but the file may be gone since
            core.downloads.clear_downloads([transfer])
            transfer = None

        if transfer is None:
            core.downloads.enqueue_download(user, path, folder_path=folder, size=size, file_attributes=attributes)
            transfer = self.transfer(user, path)
        else:
            core.downloads.retry_download(transfer)

        if transfer is None:
            # Cleared itself on completion: the file was already there
            self.finished(user, path, self.complete_path(user, path, size, folder))
            return

        self.report(transfer)

        if transfer.status == TransferStatus.FINISHED:
            self.finished(user, path, self.complete_path(user, path, size, transfer.folder_path))

    @staticmethod
    def complete_path(user, path, size, folder=None):
        file_path, _exists = core.downloads.get_complete_download_file_path(user, path, size, folder)
        return file_path

    def finished(self, user, path, file_path):
        self.ours.discard((user, path))
        self.last_sent.pop((user, path), None)

        if (user, path) in self.quiet:
            # Once Nicotine+ is done with it, take it off the download list
            on_main_thread(self.tidy, user, path)

        self.tell({"ev": "finished", "user": user, "path": path, "file": file_path})

    def tidy(self, user, path):
        self.quiet.discard((user, path))
        transfer = self.transfer(user, path)
        if transfer is not None and transfer.status == TransferStatus.FINISHED:
            core.downloads.clear_downloads([transfer])

    def report(self, transfer):
        self.tell({
            "ev": "transfer", "user": transfer.username, "path": transfer.virtual_path,
            "status": transfer.status or TransferStatus.QUEUED, "done": transfer.current_byte_offset or 0,
            "size": transfer.size, "speed": transfer.speed or 0, "queue": transfer.queue_position or 0
        })

    def on_transfer(self, transfer, *_args):

        key = self.key(transfer)

        if key not in self.ours or transfer.status == TransferStatus.FINISHED:
            # download_finished_notification follows with the real file name
            return

        now = time.monotonic()

        if transfer.status == TransferStatus.TRANSFERRING and now - self.last_sent.get(key, 0) < 0.4:
            return

        self.last_sent[key] = now
        self.report(transfer)

    def on_abort(self, transfer, *_args):
        if self.key(transfer) in self.ours:
            self.report(transfer)

    def download_finished_notification(self, user, virtual_path, real_path):
        if (user, virtual_path) in self.ours:
            self.finished(user, virtual_path, real_path)
