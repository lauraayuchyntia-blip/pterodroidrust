# PteroDroid — Panel Pterodactyl Full Rust (No-Root Android 10)

Panel server bergaya Pterodactyl yang ditulis **100% Rust** untuk **Infinix Hot 9 Play (X680B, Android 10, arm64-v8a)** di **Termux** — tanpa root, tanpa Node.js, tanpa MySQL/Redis eksternal.

## Arsitektur & Batas RAM ≤ 32 MB
- **Single binary**: Backend (`axum` + `tokio`), database (`SQLite` embedded), dan UI web (`rust-embed`) disatukan dalam 1 binary Rust.
- **Mode Hemat RAM**: Default `--low-ram --workers 1`, page cache SQLite dibatasi ~1.5 MB, log console dibatasi ring-buffer 200 baris per server.
- **Engine Docker-like No-Root**:
  - **Native Termux** (disarankan, paling ringan): jalankan binary Go/Whatsmeow, Python, PHP, Java, web statis langsung dengan isolasi folder.
  - **PRoot Rootfs** (opsional): jalankan rootfs Linux ringan (`alpine-arm64` / `debian-arm64`) menggunakan `proot --link2symlink -0` tanpa root.

## Role (RBAC) Bawaan
1. **Owner**: akses penuh, pengaturan sistem, audit log, hapus/edit semua user & server.
2. **Admin**: kelola user (selain Owner), Egg, dan semua server.
3. **Reseller**: buat sub-user (`user`) & server dalam kuota RAM/jumlah server.
4. **Support / Moderator**: pantau console & start/stop/restart tanpa menghapus server atau mengubah sistem.
5. **User**: kelola server miliknya saja (console, file manager, startup).

## Cara Pasang (Disarankan via GitHub Actions)
1. Push folder ini ke repo GitHub kamu.
2. Buka tab **Actions** → jalankan workflow **Build PteroDroid ARM64 (Android/Termux)**.
3. Download artifact `pterodroid-android10-arm64.tar.gz` ke HP dan ekstrak di Termux.
4. Jalankan installer interaktif:
   ```bash
   chmod +x install.sh pterodroid
   ./install.sh
   ```
5. Jalankan panel:
   ```bash
   pterodroid-start
   ```
6. Buka browser Chrome/Android ke `http://127.0.0.1:8080` → isi **Setup Awal** untuk membuat akun Owner.
