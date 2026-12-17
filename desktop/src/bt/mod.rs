// Bluetooth の係の部品 (src/bin/aibt.rs が使う)。Linux はカーネルに Bluetooth の socket があって BlueZ が話すが、aios は
// ここで HCI から話して、できた入力の装置だけを /dev/uhid でカーネルに渡す
mod classic;
mod crypto;
pub mod daemon;
mod hci;
mod le;
mod link;
mod port;
mod rtl;
mod sdp;
mod store;
mod uhid;
