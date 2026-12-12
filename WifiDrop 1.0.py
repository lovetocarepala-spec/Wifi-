import ctypes
import http.server
import json
import os
import platform
import socket
import socketserver
import subprocess
import threading
import time
import tkinter as tk
from tkinter import filedialog, messagebox, ttk
import urllib.parse
import urllib.request

from PIL import Image, ImageTk
import qrcode

# -------------------------------------------------------------
# Common Utility: Keep System Awake
# -------------------------------------------------------------
class KeepAwake:
    def __init__(self):
        self.os_type = platform.system()
        self.mac_process = None

    def prevent_sleep(self):
        """Prevents the system from sleeping during transfer."""
        if self.os_type == 'Windows':
            ctypes.windll.kernel32.SetThreadExecutionState(0x80000000 | 0x00000001)
        elif self.os_type == 'Darwin':
            self.mac_process = subprocess.Popen(['caffeinate', '-i'])

    def allow_sleep(self):
        """Restores normal sleep behavior."""
        if self.os_type == 'Windows':
            ctypes.windll.kernel32.SetThreadExecutionState(0x80000000)
        elif self.os_type == 'Darwin' and self.mac_process:
            self.mac_process.terminate()
            self.mac_process = None

def get_local_ip():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("10.255.255.255", 1))
        ip = s.getsockname()[0]
    except Exception:
        ip = "127.0.0.1"
    finally:
        s.close()
    return ip

# -------------------------------------------------------------
# Sender HTTP Request Handler
# -------------------------------------------------------------
class SecureFileHandler(http.server.SimpleHTTPRequestHandler):
    shared_files = {}
    app_instance = None

    def update_gui_status(self, text, progress):
        if self.app_instance:
            self.app_instance.root.after(0, self.app_instance.update_progress, text, progress)

    def do_GET(self):
        if self.path == "/manifest.json":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            manifest = {"files": list(self.shared_files.keys())}
            self.wfile.write(json.dumps(manifest).encode('utf-8'))
            return

        if self.path == "/":
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()

            html = """
            <html>
            <head>
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <style>
                    body { font-family: sans-serif; padding: 20px; }
                    .file-link { display: block; padding: 15px; margin: 10px 0; background: #2196F3; color: white; text-decoration: none; border-radius: 8px; text-align: left; font-weight: bold;}
                </style>
            </head>
            <body>
                <h2>Shared Files & Folders</h2>
            """
            for url_path in self.shared_files.keys():
                filename = urllib.parse.unquote(url_path[1:])
                html += f'<a class="file-link" href="{urllib.parse.quote(url_path, safe="/")}">{filename}</a>'

            html += "</body></html>"
            self.wfile.write(html.encode('utf-8'))
            return

        decoded_path = urllib.parse.unquote(self.path)

        if decoded_path in self.shared_files:
            target_file_path = self.shared_files[decoded_path]
            target_file_name = os.path.basename(target_file_path)

            try:
                with open(target_file_path, "rb") as f:
                    fs = os.fstat(f.fileno())
                    file_size = fs[6]

                    self.send_response(200)
                    self.send_header("Content-Type", "application/octet-stream")
                    self.send_header(
                        "Content-Disposition",
                        f'attachment; filename="{target_file_name}"',
                    )
                    self.send_header("Content-Length", str(file_size))
                    self.end_headers()

                    chunk_size = 64 * 1024
                    bytes_sent = 0

                    self.update_gui_status(f"Sending: {target_file_name[:15]}...", 0)

                    while True:
                        chunk = f.read(chunk_size)
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        bytes_sent += len(chunk)
                        progress = (bytes_sent / file_size) * 100
                        self.update_gui_status(f"Sending... {int(progress)}%", progress)

                    self.update_gui_status("Ready / Transfer Complete!", 100)

            except Exception as e:
                self.send_response(500)
                self.end_headers()
                self.update_gui_status("Transfer Failed or Interrupted!", 0)
                print(f"File transfer failed: {e}")
        else:
            self.send_response(403)
            self.end_headers()
            self.wfile.write(b"403 Forbidden: Authorized file access only or file not found.")

# -------------------------------------------------------------
# Sender Tab Frame
# -------------------------------------------------------------
class SenderTab(ttk.Frame):
    def __init__(self, parent, root):
        super().__init__(parent)
        self.root = root

        self.server = None
        self.server_thread = None
        self.broadcast_thread = None
        self.is_broadcasting = False
        self.port = 8080
        self.current_url = ""
        self.selected_items = []
        self.awake = KeepAwake()

        # Header
        tk.Label(self, text="Send Files & Folders", font=("Helvetica", 14, "bold"), pady=8).pack()
        tk.Label(self, text="Choose items and click Start Sharing.", font=("Helvetica", 9), fg="gray").pack()

        # Selection Buttons
        btn_frame = tk.Frame(self)
        btn_frame.pack(pady=8)
        tk.Button(btn_frame, text="Add Files", font=("Helvetica", 9), command=self.add_files).pack(side="left", padx=4)
        tk.Button(btn_frame, text="Add Folder", font=("Helvetica", 9), command=self.add_folder).pack(side="left", padx=4)
        tk.Button(btn_frame, text="Clear List", font=("Helvetica", 9), command=self.clear_list).pack(side="left", padx=4)

        self.file_label = tk.Label(self, text="0 items selected", font=("Helvetica", 9, "italic"), fg="red")
        self.file_label.pack(pady=2)

        self.share_btn = tk.Button(
            self, text="Start Sharing", font=("Helvetica", 10, "bold"), bg="#2196F3", fg="white", padx=10, pady=4, command=self.start_sharing_process,
        )
        self.share_btn.pack(pady=6)

        # QR Display
        self.qr_label = tk.Label(self)
        self.qr_label.pack(pady=4)

        self.instruction_label = tk.Label(self, text="", font=("Helvetica", 9, "bold"), fg="green")
        self.instruction_label.pack(pady=2)

        # Receiver URL Display
        url_frame = tk.Frame(self)
        url_frame.pack(pady=4, fill="x", padx=30)
        tk.Label(url_frame, text="Direct Receiver URL:", font=("Helvetica", 8, "bold")).pack(anchor="w")
        self.url_display_var = tk.StringVar()
        self.url_entry = tk.Entry(url_frame, textvariable=self.url_display_var, font=("Helvetica", 9), state="readonly", justify="center")
        self.url_entry.pack(fill="x", pady=2)

        # Progress / Status
        self.status_label = tk.Label(self, text="", font=("Helvetica", 9, "bold"), fg="#FF9800")
        self.status_label.pack(pady=(6, 0))

        self.progress_var = tk.DoubleVar()
        self.progress_bar = ttk.Progressbar(self, variable=self.progress_var, maximum=100, length=320)
        self.progress_bar.pack(pady=4)

    def add_files(self):
        file_paths = filedialog.askopenfilenames(title="Select Documents to Transfer")
        for fp in file_paths:
            self.selected_items.append(('file', fp))
        self.update_item_count_label()

    def add_folder(self):
        folder_path = filedialog.askdirectory(title="Select Folder to Transfer")
        if folder_path:
            self.selected_items.append(('folder', folder_path))
        self.update_item_count_label()

    def clear_list(self):
        self.selected_items.clear()
        self.stop_server()
        self.qr_label.config(image='')
        self.instruction_label.config(text="")
        self.update_item_count_label()
        self.url_entry.config(state="normal")
        self.url_display_var.set("")
        self.url_entry.config(state="readonly")

    def update_item_count_label(self):
        count = len(self.selected_items)
        if count > 0:
            self.file_label.config(text=f"{count} item(s) selected", fg="black")
        else:
            self.file_label.config(text="0 items selected", fg="red")

    def start_sharing_process(self):
        if not self.selected_items:
            messagebox.showwarning("No Items", "Please add files or folders first!")
            return

        self.stop_server()
        self.awake.prevent_sleep()

        SecureFileHandler.shared_files = {}
        for item_type, fp in self.selected_items:
            if item_type == 'file':
                file_name = os.path.basename(fp)
                safe_url_path = "/" + file_name
                SecureFileHandler.shared_files[safe_url_path] = fp
            elif item_type == 'folder':
                base_folder_name = os.path.basename(fp)
                for root_dir, _, files in os.walk(fp):
                    for file in files:
                        full_path = os.path.join(root_dir, file)
                        rel_path = os.path.relpath(full_path, fp)
                        url_path = f"/{base_folder_name}/{rel_path}".replace('\\', '/')
                        SecureFileHandler.shared_files[url_path] = full_path

        SecureFileHandler.app_instance = self

        local_ip = get_local_ip()
        self.current_url = f"http://{local_ip}:{self.port}"

        self.url_entry.config(state="normal")
        self.url_display_var.set(self.current_url)
        self.url_entry.config(state="readonly")

        qr = qrcode.QRCode(box_size=3, border=2)
        qr.add_data(self.current_url)
        qr.make(fit=True)
        qr_img = qr.make_image(fill_color="black", back_color="white")

        self.tk_qr_img = ImageTk.PhotoImage(qr_img)
        self.qr_label.config(image=self.tk_qr_img)

        self.instruction_label.config(text="Broadcasting to local network...")
        self.update_progress("Waiting for device connection...", 0)
        self.start_server()

    def update_progress(self, status_text, progress_value):
        self.status_label.config(text=status_text)
        if progress_value >= 100:
            self.status_label.config(fg="green")
        elif progress_value > 0:
            self.status_label.config(fg="blue")
        else:
            self.status_label.config(fg="#FF9800")
        self.progress_var.set(progress_value)

    def start_server(self):
        def serve():
            socketserver.TCPServer.allow_reuse_address = True
            with socketserver.TCPServer(("", self.port), SecureFileHandler) as httpd:
                self.server = httpd
                httpd.serve_forever()

        self.server_thread = threading.Thread(target=serve, daemon=True)
        self.server_thread.start()

        self.is_broadcasting = True
        self.broadcast_thread = threading.Thread(target=self.broadcast_url, daemon=True)
        self.broadcast_thread.start()

    def broadcast_url(self):
        udp_port = 50050
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        message = f"WIFI_BEAMER_URL:{self.current_url}".encode('utf-8')

        while self.is_broadcasting:
            try:
                sock.sendto(message, ("<broadcast>", udp_port))
            except Exception:
                pass
            time.sleep(2)
        sock.close()

    def stop_server(self):
        self.is_broadcasting = False
        if self.server:
            self.server.shutdown()
            self.server.server_close()
            self.server = None
        self.awake.allow_sleep()

# -------------------------------------------------------------
# Receiver Tab Frame
# -------------------------------------------------------------
class ReceiverTab(ttk.Frame):
    def __init__(self, parent, root):
        super().__init__(parent)
        self.root = root

        self.download_thread = None
        self.discovery_thread = None
        self.is_searching = False
        self.awake = KeepAwake()

        # Header
        tk.Label(self, text="Receive Files & Folders", font=("Helvetica", 14, "bold"), pady=8).pack()
        tk.Label(self, text="Click Auto-Discover, or enter the URL manually.", font=("Helvetica", 9), fg="gray").pack()

        # Destination Folder Frame
        dest_frame = tk.Frame(self)
        dest_frame.pack(pady=8, fill="x", padx=20)

        default_dir = os.path.expanduser("~/Desktop")
        self.dest_path = tk.StringVar(value=default_dir)

        tk.Label(dest_frame, text="Save Destination:", font=("Helvetica", 9, "bold")).pack(anchor="w")
        folder_select_frame = tk.Frame(dest_frame)
        folder_select_frame.pack(fill="x")

        self.dest_entry = tk.Entry(folder_select_frame, textvariable=self.dest_path, font=("Helvetica", 9), state="readonly")
        self.dest_entry.pack(side="left", fill="x", expand=True, padx=(0, 5))
        tk.Button(folder_select_frame, text="Browse...", command=self.browse_folder).pack(side="right")

        # Auto-Discovery Action
        self.discover_btn = tk.Button(
            self, text="Auto-Discover & Download", font=("Helvetica", 10, "bold"), bg="#2196F3", fg="white", padx=10, pady=6, command=self.start_discovery,
        )
        self.discover_btn.pack(pady=8)

        tk.Label(self, text="--- OR Manual Entry ---", font=("Helvetica", 9, "italic"), fg="gray").pack(pady=4)

        # Manual URL
        url_frame = tk.Frame(self)
        url_frame.pack(pady=4, fill="x", padx=20)

        self.url_entry = tk.Entry(url_frame, font=("Helvetica", 10))
        self.url_entry.pack(side="left", fill="x", expand=True, padx=(0, 5))
        self.url_entry.insert(0, "http://")

        self.manual_btn = tk.Button(url_frame, text="Download", font=("Helvetica", 9, "bold"), command=self.start_manual_download)
        self.manual_btn.pack(side="right")

        # Progress / Status
        self.status_label = tk.Label(self, text="Ready", font=("Helvetica", 9, "bold"), fg="gray")
        self.status_label.pack(pady=(12, 4))

        self.progress_var = tk.DoubleVar()
        self.progress_bar = ttk.Progressbar(self, variable=self.progress_var, maximum=100, length=320)
        self.progress_bar.pack(pady=4)

    def browse_folder(self):
        folder = filedialog.askdirectory(initialdir=self.dest_path.get())
        if folder:
            self.dest_path.set(folder)

    def update_gui(self, status, progress, color="black"):
        self.status_label.config(text=status, fg=color)
        self.progress_var.set(progress)

    def start_discovery(self):
        if self.is_searching:
            return

        self.is_searching = True
        self.discover_btn.config(state="disabled", text="Searching Network...")
        self.manual_btn.config(state="disabled")
        self.update_gui("Listening for sender on local network...", 0, "#FF9800")

        self.discovery_thread = threading.Thread(target=self.listen_for_broadcast, daemon=True)
        self.discovery_thread.start()

    def listen_for_broadcast(self):
        udp_ip = "0.0.0.0"
        udp_port = 50050

        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)

        try:
            sock.bind((udp_ip, udp_port))
            sock.settimeout(1.0)
        except Exception as e:
            self.root.after(0, self.update_gui, f"Socket bind error: {e}", 0, "red")
            self.is_searching = False
            self.root.after(0, self.discovery_failed)
            return

        found_url = None
        for _ in range(15):
            if not self.is_searching:
                break
            try:
                data, _ = sock.recvfrom(1024)
                message = data.decode('utf-8')
                if message.startswith("WIFI_BEAMER_URL:"):
                    found_url = message.split("WIFI_BEAMER_URL:")[1]
                    break
            except socket.timeout:
                continue
            except Exception as e:
                print(f"Socket error: {e}")
                break

        sock.close()
        self.is_searching = False

        if found_url:
            self.root.after(0, self.auto_download_found, found_url)
        else:
            self.root.after(0, self.discovery_failed)

    def auto_download_found(self, url):
        self.url_entry.delete(0, tk.END)
        self.url_entry.insert(0, url)
        self.start_manual_download()

    def discovery_failed(self):
        self.discover_btn.config(state="normal", text="Auto-Discover & Download")
        self.manual_btn.config(state="normal")
        self.update_gui("No sender found. Try again or enter manually.", 0, "red")

    def start_manual_download(self):
        base_url = self.url_entry.get().strip()
        if not base_url or base_url == "http://":
            messagebox.showwarning("Warning", "Please enter a valid Sender URL.")
            return

        safe_dest_dir = self.dest_path.get()
        self.discover_btn.config(state="disabled")
        self.manual_btn.config(state="disabled")

        self.download_thread = threading.Thread(
            target=self.download_files_routine, args=(base_url, safe_dest_dir), daemon=True
        )
        self.download_thread.start()

    def download_files_routine(self, base_url, dest_dir):
        try:
            self.awake.prevent_sleep()
            self.root.after(0, self.update_gui, "Fetching file list...", 0, "blue")

            clean_base_url = base_url.rstrip("/")
            manifest_url = f"{clean_base_url}/manifest.json"

            req = urllib.request.Request(manifest_url, headers={"User-Agent": "Mozilla/5.0"})
            with urllib.request.urlopen(req, timeout=5) as response:
                manifest_data = json.loads(response.read().decode('utf-8'))

            files_to_download = manifest_data.get("files", [])
            total_files = len(files_to_download)

            if total_files == 0:
                self.root.after(0, self.update_gui, "No files shared on server.", 0, "red")
                return

            for index, file_path in enumerate(files_to_download, start=1):
                file_url = clean_base_url + urllib.parse.quote(file_path, safe='/')
                self.download_single_file(file_url, file_path, index, total_files, dest_dir)

            self.root.after(0, self.update_gui, f"All {total_files} files downloaded successfully!", 100, "green")
            self.root.after(0, lambda: messagebox.showinfo("Success", f"All files saved to:\n{dest_dir}"))

        except Exception as e:
            self.root.after(0, self.update_gui, "Download Sequence Failed!", 0, "red")
            self.root.after(0, lambda: messagebox.showerror("Error", f"Failed to download files:\n{str(e)}"))

        finally:
            self.awake.allow_sleep()
            self.root.after(0, lambda: self.discover_btn.config(state="normal", text="Auto-Discover & Download"))
            self.root.after(0, lambda: self.manual_btn.config(state="normal"))

    def download_single_file(self, file_url, manifest_file_path, current_index, total_files, dest_dir):
        req = urllib.request.Request(file_url, headers={"User-Agent": "Mozilla/5.0"})
        with urllib.request.urlopen(req, timeout=10) as response:
            rel_path = urllib.parse.unquote(manifest_file_path.lstrip('/'))
            rel_path = os.path.normpath(rel_path)

            save_file_path = os.path.join(dest_dir, rel_path)
            os.makedirs(os.path.dirname(save_file_path), exist_ok=True)

            total_length = response.headers.get("Content-Length")
            file_size = int(total_length) if total_length else None

            chunk_size = 64 * 1024
            downloaded = 0
            display_filename = os.path.basename(save_file_path)

            with open(save_file_path, "wb") as out_file:
                while True:
                    chunk = response.read(chunk_size)
                    if not chunk:
                        break
                    out_file.write(chunk)
                    downloaded += len(chunk)

                    if file_size:
                        progress = (downloaded / file_size) * 100
                        status = f"File {current_index}/{total_files}: {display_filename[:15]}... ({int(progress)}%)"
                    else:
                        progress = 50
                        status = f"File {current_index}/{total_files}: Downloaded {downloaded // 1024} KB"

                    self.root.after(0, self.update_gui, status, progress, "blue")

# -------------------------------------------------------------
# Main Application Shell
# -------------------------------------------------------------
class UnifiedWifiDropApp:
    def __init__(self, root):
        self.root = root
        self.root.title("Wi-Fi File Drop (Send & Receive)")
        self.root.geometry("450x640")
        self.root.resizable(False, False)

        notebook = ttk.Notebook(root)
        notebook.pack(fill="both", expand=True)

        self.sender_tab = SenderTab(notebook, root)
        self.receiver_tab = ReceiverTab(notebook, root)

        notebook.add(self.sender_tab, text=" Send ")
        notebook.add(self.receiver_tab, text=" Receive ")

        self.root.protocol("WM_DELETE_WINDOW", self.on_closing)

    def on_closing(self):
        self.sender_tab.stop_server()
        self.receiver_tab.awake.allow_sleep()
        self.root.destroy()

if __name__ == "__main__":
    root = tk.Tk()
    app = UnifiedWifiDropApp(root)
    root.mainloop()