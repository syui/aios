// 装置を動かすもの (kernel.json の type driver)。class ごとのディレクトリに 1 つずつ。ほかのファイルは crate::NAME で呼ぶ
// (main.rs が出す)。装置によらない部分 (usb.rs、block.rs、net.rs、input.rs、drm.rs、sound.rs など) は src のほうに
pub mod bus {
    pub mod pci;
    pub mod virtio;
}
pub mod disk {
    pub mod ahci;
    pub mod nvme;
    pub mod sd;
    pub mod virtio_blk;
}
pub mod gpu {
    pub mod gpu;
    #[cfg(aios_nvidia)]
    pub mod nvdrm;
    #[cfg(aios_nvidia)]
    pub mod nvidia;
    pub mod simpledrm;
    pub mod virtgpu;
}
pub mod hwmon {
    pub mod applesmc;
}
pub mod input {
    pub mod playstation;
    pub mod usbhid;
}
pub mod net {
    pub mod ax88772;
    pub mod r8169;
    pub mod virtio_net;
}
pub mod rng {
    pub mod bcm2835_rng;
    pub mod virtio_rng;
}
pub mod sound {
    pub mod hda;
    pub mod virtio_snd;
}
pub mod usb {
    pub mod ehci;
    pub mod uas;
    pub mod usbstor;
    pub mod xhci;
}
pub mod watchdog {
    pub mod itco;
    pub mod sp5100;
    pub mod wdat;

    /// 起動のとき (pci::init のあと): ACPI の表があればそれ、なければチップセットのもの
    pub fn init() {
        if !wdat::init() {
            itco::init();
            sp5100::init();
        }
    }
}
