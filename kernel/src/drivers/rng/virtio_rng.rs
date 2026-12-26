// virtio-rng (QEMU の -device virtio-rng-device): ホストの乱数を rand の池に入れる (rand.rs)。
// 起こしたときに 64 バイト、あとは rand が 60 秒ごとに取りにくる (set_source)。どちらも返るまで回って待つ
// (QEMU はすぐ返す。0.1 秒で返らなければ、それからは使わない)。割り込みは使わない。hw_random (hwrng.rs) に
// virtio_rng.0 として置き、/dev/hwrng からも読む。/sys/bus/virtio/drivers/virtio_rng の unbind と bind で
// はなしたりつかみなおしたりする (Linux の virtrng_remove と virtrng_probe)。ちがい: つかむのは 1 つだけ
use crate::memlayout::v2p;
use crate::spinlock::SpinLock;
use crate::virtio::{self, Mmio, Queue, DESC_WRITE};

const DEVICE_ENTROPY: u32 = 4;

/// hw_random の名前 (Linux は virtio_rng.N の N を装置ごとに。aios はつかむのが 1 つだけ)
const NAME: &str = "virtio_rng.0";
const ENOMEM: i64 = 12;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;

struct Rng {
    /// virtioN の N
    k: usize,
    mmio: Mmio,
    q: Queue,
    /// 装置が書くところ
    buf: [u8; 64],
    /// 返ってこなかった (もう使わない)
    dead: bool,
}

// Queue は生のポインタを持つが、さわるのは RNG のロックを持った人だけ
unsafe impl Send for Rng {}

static RNG: SpinLock<Option<Rng>> = SpinLock::new(None);

/// 見つかったら、64 バイトを rand へ入れて true
pub fn init() -> bool {
    if start(0).is_err() {
        return false;
    }
    let mut b = [0u8; 64];
    let n = read(&mut b);
    crate::rand::seed("virtio-rng", &b[..n]);
    crate::crypto::wipe(&mut b);
    crate::rand::set_source(crate::hwrng::fill);
    true
}

/// 乱数の装置の nth 番目 (0 から) をつかんで hw_random に置く (Linux の virtrng_probe)
fn start(nth: usize) -> Result<(), i64> {
    let (mmio, _) = virtio::probe_nth(DEVICE_ENTROPY, 0, nth).ok_or(-ENODEV)?;
    let mut q = Queue::new(&mmio, 0, 2).ok_or(-ENOMEM)?;
    // 答えは回って待つ (read) ので、割り込みは頼まない (gpu.rs と同じ)
    q.no_interrupt();
    // QEMU は、頼まなくても、はじめて使い終えたときだけは割り込む (virtio_split_should_notify の signalled_used_valid)
    crate::irqact::request(mmio.irq, |_| {});
    virtio::ready(&mmio);
    let k = virtio::index_of(mmio.base).unwrap_or(0);
    *RNG.lock() = Some(Rng { k, mmio, q, buf: [0; 64], dead: false });
    crate::hwrng::register(NAME, read);
    Ok(())
}

/// /sys/bus/virtio/drivers/virtio_rng/unbind (Linux の unbind_store と virtrng_remove: つかんでいなければ ENODEV)
pub fn unbind(k: usize) -> Result<(), i64> {
    let r = {
        let mut g = RNG.lock();
        if g.as_ref().map(|r| r.k) != Some(k) {
            return Err(-ENODEV);
        }
        g.take()
    };
    crate::hwrng::unregister(NAME);
    virtio::release(k);
    if let Some(r) = r {
        r.q.free();
    }
    Ok(())
}

/// /sys/bus/virtio/drivers/virtio_rng/bind (Linux の bind_store: 乱数の装置でなければ ENODEV、もうドライバが
/// つかんでいれば EBUSY)
pub fn bind(k: usize) -> Result<(), i64> {
    let devs = virtio::devices();
    let d = devs.get(k).filter(|d| d.id == DEVICE_ENTROPY).ok_or(-ENODEV)?;
    if d.driver.is_some() || RNG.lock().is_some() {
        return Err(-EBUSY);
    }
    start(devs[..k].iter().filter(|d| d.id == DEVICE_ENTROPY).count())
}

/// out にホストの乱数を (64 バイトまで)。入れたバイト数 (ほかの人が使っているところなら 0)
fn read(out: &mut [u8]) -> usize {
    let Some(mut g) = RNG.try_lock() else { return 0 };
    let Some(r) = g.as_mut().filter(|r| !r.dead) else { return 0 };
    let n = out.len().min(r.buf.len());
    *r.q.desc(0) = virtio::Desc { addr: v2p(r.buf.as_mut_ptr() as usize) as u64, len: n as u32, flags: DESC_WRITE, next: 0 };
    r.q.push(0);
    r.q.notify(&r.mmio);
    let t0 = crate::timer::uptime_ns();
    loop {
        if let Some((_, len)) = r.q.pop_used() {
            r.mmio.ack();
            let len = (len as usize).min(n);
            out[..len].copy_from_slice(&r.buf[..len]);
            crate::crypto::wipe(&mut r.buf);
            return len;
        }
        if crate::timer::uptime_ns().wrapping_sub(t0) > 100_000_000 {
            r.dead = true;
            println!("virtio-rng: no answer in 0.1 s (not used any more)");
            return 0;
        }
        core::hint::spin_loop();
    }
}
