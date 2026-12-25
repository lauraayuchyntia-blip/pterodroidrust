#!/data/data/com.termux/files/usr/bin/bash
set -euo pipefail

DATA_DIR="${HOME}/.pterodroid"
BIN_PATH="${PREFIX:-/data/data/com.termux/files/usr}/bin/pterodroid"

echo "=========================================="
echo "  PteroDroid Installer (Android 10 Termux)"
echo "  Target: Infinix Hot 9 Play (arm64-v8a)"
echo "=========================================="
echo ""

ARCH="$(uname -m)"
echo "[1] Arsitektur terdeteksi: ${ARCH}"
if [[ "${ARCH}" != "aarch64" && "${ARCH}" != "arm64" ]]; then
  echo "Peringatan: script ini dioptimalkan untuk aarch64/arm64-v8a."
fi

echo ""
echo "Pilih mode engine default:"
echo "  1) Native Termux (PALING HEMAT RAM, disarankan)"
echo "  2) PRoot Rootfs  (Isolasi ala Docker no-root + pasang proot)"
read -r -p "Pilihan [1/2]: " MODE_CHOICE
MODE_CHOICE="${MODE_CHOICE:-1}"

read -r -p "Port panel web [8080]: " PANEL_PORT
PANEL_PORT="${PANEL_PORT:-8080}"

echo ""
echo "Pilih sumber binary PteroDroid:"
echo "  1) Pakai binary prebuilt (./pterodroid) - CEPAT, hemat RAM HP"
echo "  2) Build dari source (cargo build --release) - BERAT di HP"
read -r -p "Pilihan [1/2]: " BUILD_CHOICE
BUILD_CHOICE="${BUILD_CHOICE:-1}"

if [[ "${MODE_CHOICE}" == "2" ]]; then
  echo "[*] Memasang proot & utilitas ringan..."
  pkg install -y proot curl tar || true
fi

mkdir -p "${DATA_DIR}/servers" "${DATA_DIR}/rootfs"

if [[ "${BUILD_CHOICE}" == "2" ]]; then
  echo "[!] Peringatan: compile Rust di Infinix Hot 9 Play bisa makan waktu & RAM."
  echo "[*] Membatasi job compile (-j 1) agar aman..."
  pkg install -y rust clang binutils || true
  cargo build --release -j 1
  cp target/release/pterodroid "${BIN_PATH}"
  chmod +x "${BIN_PATH}"
else
  if [[ -f "./pterodroid" ]]; then
    cp ./pterodroid "${BIN_PATH}"
    chmod +x "${BIN_PATH}"
  else
    echo "[!] File ./pterodroid belum ada."
    echo "    Silakan upload/build via GitHub Actions (.github/workflows/build-termux.yml)"
    echo "    lalu taruh binary 'pterodroid' di folder ini dan jalankan ulang install.sh."
    exit 1
  fi
fi

# Buat helper start script
cat > "${PREFIX:-/data/data/com.termux/files/usr}/bin/pterodroid-start" <<EOF
#!/data/data/com.termux/files/usr/bin/bash
exec pterodroid --host 0.0.0.0 --port ${PANEL_PORT} --data-dir "${DATA_DIR}" --low-ram --workers 1
EOF
chmod +x "${PREFIX:-/data/data/com.termux/files/usr}/bin/pterodroid-start"

echo ""
echo "=========================================="
echo " Selesai dipasang!"
echo " Jalankan dengan : pterodroid-start"
echo " Buka di browser : http://127.0.0.1:${PANEL_PORT}"
echo " Mode RAM        : HEMAT <= 32 MB (1 worker)"
echo " Setup pertama   : Buat akun Owner di browser"
echo "=========================================="
