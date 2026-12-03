package com.tvcontrol.mirror;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Build;
import android.os.Bundle;
import android.view.KeyEvent;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.widget.FrameLayout;

import java.io.BufferedInputStream;
import java.io.DataInputStream;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Shows the laptop's screen. The laptop connects to port 8765 and sends either
 *  - H.264 video: the int 0x48323634 ("H264"), width, height, then [4-byte length][H.264 data] packets
 *    (decoded in hardware: smooth and light on the Wi-Fi), or
 *  - JPEG pictures: [4-byte length][JPEG bytes] (older laptops / fallback).
 * A length of 0 means "stop": the app closes. Laptop sound comes on port 8766.
 */
public class MainActivity extends Activity implements SurfaceHolder.Callback {
    static final int PORT = 8765;
    static final int AUDIO_PORT = 8766;  // laptop sound: [4-byte sample rate] then 16-bit stereo PCM
    static final int MAGIC_H264 = 0x48323634;

    private FrameLayout root;
    private SurfaceView msgView;
    private SurfaceHolder holder;
    private volatile boolean running = true;
    private ServerSocket server, audioServer;
    private final Paint text = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Object surfaceLock = new Object();
    private volatile boolean surfaceValid;

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        msgView = new SurfaceView(this);
        msgView.getHolder().addCallback(this);
        root.addView(msgView, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT));
        setContentView(root);
        text.setColor(Color.rgb(200, 200, 200));
        text.setTextSize(34);
        text.setTextAlign(Paint.Align.CENTER);
        new Thread(new Runnable() {
            @Override
            public void run() {
                serve();
            }
        }, "mirror").start();
        new Thread(new Runnable() {
            @Override
            public void run() {
                audioServe();
            }
        }, "audio").start();
    }

    @Override
    public void surfaceCreated(SurfaceHolder h) {
        synchronized (surfaceLock) {
            holder = h;
            surfaceValid = true;
        }
        if (!connected) message("Waiting for the laptop…");
    }

    @Override
    public void surfaceChanged(SurfaceHolder h, int f, int w, int hh) {
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder h) {
        synchronized (surfaceLock) {   // waits for any frame being drawn, then blocks new ones
            surfaceValid = false;
        }
    }

    private void stop() {
        running = false;
        try {
            if (server != null) server.close();
        } catch (IOException ignored) {
        }
        try {
            if (audioServer != null) audioServer.close();
        } catch (IOException ignored) {
        }
    }

    private void message(String msg) {
        synchronized (surfaceLock) {
            if (!surfaceValid) return;
            Canvas c = holder.lockCanvas();
            if (c == null) return;
            c.drawColor(Color.BLACK);
            c.drawText(msg, c.getWidth() / 2f, c.getHeight() / 2f, text);
            holder.unlockCanvasAndPost(c);
        }
    }

    private void closeApp() {
        running = false;
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                finish();
            }
        });
    }

    /** Plays the laptop's sound. Never lets more than ~0.2 s pile up, so sound stays in step. */
    private void audioServe() {
        try {
            audioServer = new ServerSocket();
            audioServer.setReuseAddress(true);
            audioServer.bind(new InetSocketAddress(AUDIO_PORT));
        } catch (IOException e) {
            return;
        }
        while (running) {
            try (Socket s = audioServer.accept()) {
                s.setTcpNoDelay(true);
                DataInputStream in = new DataInputStream(new BufferedInputStream(s.getInputStream(), 1 << 16));
                int rate = in.readInt();
                if (rate < 8000 || rate > 192000) continue;
                int bytesPerSec = rate * 4;
                int min = AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_STEREO,
                        AudioFormat.ENCODING_PCM_16BIT);
                AudioTrack track = new AudioTrack(AudioManager.STREAM_MUSIC, rate,
                        AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT,
                        Math.max(min, bytesPerSec / 8), AudioTrack.MODE_STREAM);
                track.play();
                byte[] buf = new byte[(bytesPerSec / 50) & ~3];  // 20 ms
                try {
                    while (running) {
                        in.readFully(buf);
                        int backlog = in.available();
                        if (backlog > bytesPerSec / 5) {  // fell behind: jump to now
                            in.skipBytes((backlog - bytesPerSec / 20) & ~3);
                        }
                        track.write(buf, 0, buf.length);
                    }
                } finally {
                    track.stop();
                    track.release();
                }
            } catch (IOException e) {
                // laptop stopped sending sound: wait for it again
            }
        }
    }

    private void serve() {
        try {
            server = new ServerSocket();
            server.setReuseAddress(true);
            server.bind(new InetSocketAddress(PORT));
        } catch (IOException e) {
            message("Laptop Mirror: cannot open port " + PORT);
            return;
        }
        Thread render = new Thread(new Runnable() {
            @Override
            public void run() {
                renderLoop();
            }
        }, "render");
        render.start();
        while (running) {
            try (Socket s = server.accept()) {
                connected = true;
                s.setTcpNoDelay(true);
                s.setReceiveBufferSize(1 << 20);
                DataInputStream in = new DataInputStream(new BufferedInputStream(s.getInputStream(), 1 << 18));
                int first = in.readInt();
                if (first == MAGIC_H264) {
                    playH264(in);
                    continue;
                }
                int len = first;
                while (running) {
                    if (len <= 0) {
                        closeApp();
                        return;
                    }
                    byte[] buf = new byte[len];
                    in.readFully(buf, 0, len);
                    synchronized (lock) {   // keep only the newest frame: never fall behind
                        latest = buf;
                        lock.notify();
                    }
                    len = in.readInt();
                }
            } catch (IOException e) {
                // laptop went away: wait for it again
            }
            connected = false;
            if (running) message("Waiting for the laptop…");
        }
    }

    // ---------------- H.264: hardware decoder straight onto its own surface ----------------
    private void playH264(DataInputStream in) throws IOException {
        final int w = in.readInt(), h = in.readInt();
        final CountDownLatch ready = new CountDownLatch(1);
        final SurfaceView[] video = new SurfaceView[1];
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                SurfaceView v = new SurfaceView(MainActivity.this);
                v.getHolder().addCallback(new SurfaceHolder.Callback() {
                    @Override
                    public void surfaceCreated(SurfaceHolder sh) {
                        ready.countDown();
                    }

                    @Override
                    public void surfaceChanged(SurfaceHolder sh, int f, int a, int b) {
                    }

                    @Override
                    public void surfaceDestroyed(SurfaceHolder sh) {
                    }
                });
                msgView.setVisibility(View.GONE);   // the codec draws on its own surface
                root.addView(v, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT));
                video[0] = v;
            }
        });
        MediaCodec codec = null;
        final boolean[] decoding = {true};
        Thread out = null;
        boolean stopApp = false;
        try {
            if (!ready.await(5, TimeUnit.SECONDS)) return;
            codec = MediaCodec.createDecoderByType("video/avc");
            MediaFormat fmt = MediaFormat.createVideoFormat("video/avc", w, h);
            if (Build.VERSION.SDK_INT >= 30) fmt.setInteger("low-latency", 1);
            codec.configure(fmt, video[0].getHolder().getSurface(), null, 0);
            codec.start();
            final MediaCodec c = codec;
            out = new Thread(new Runnable() {
                @Override
                public void run() {
                    MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                    while (decoding[0]) {
                        try {
                            int idx = c.dequeueOutputBuffer(info, 20000);
                            if (idx >= 0) c.releaseOutputBuffer(idx, true);  // show it now
                        } catch (IllegalStateException e) {
                            return;
                        }
                    }
                }
            }, "decode-out");
            out.start();
            long pts = 0;
            byte[] buf = new byte[1 << 20];
            while (running) {
                int len = in.readInt();
                if (len <= 0) {
                    stopApp = true;
                    break;
                }
                if (len > buf.length) buf = new byte[len];
                in.readFully(buf, 0, len);
                int idx = codec.dequeueInputBuffer(200000);
                if (idx < 0) continue;  // decoder busy: drop this packet
                ByteBuffer ib = codec.getInputBuffer(idx);
                ib.clear();
                if (len > ib.capacity()) {
                    codec.queueInputBuffer(idx, 0, 0, pts, 0);
                    continue;
                }
                ib.put(buf, 0, len);
                codec.queueInputBuffer(idx, 0, len, pts, 0);
                pts += 33333;
            }
        } catch (InterruptedException | RuntimeException e) {
            // decoder problem or the laptop went away
        } finally {
            decoding[0] = false;
            if (out != null) {
                try {
                    out.join(500);
                } catch (InterruptedException ignored) {
                }
            }
            if (codec != null) {
                try {
                    codec.stop();
                } catch (RuntimeException ignored) {
                }
                codec.release();
            }
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    if (video[0] != null) root.removeView(video[0]);
                    msgView.setVisibility(View.VISIBLE);
                }
            });
        }
        if (stopApp) closeApp();
    }

    // ---------------- JPEG pictures (fallback) ----------------
    private final Object lock = new Object();
    private byte[] latest;
    private volatile boolean connected;
    private int surfW, surfH;

    private void renderLoop() {
        BitmapFactory.Options opt = new BitmapFactory.Options();
        opt.inMutable = true;
        opt.inPreferredConfig = Bitmap.Config.RGB_565;
        Bitmap reuse = null;
        while (running) {
            byte[] buf;
            synchronized (lock) {
                while (latest == null && running) {
                    try {
                        lock.wait(500);
                    } catch (InterruptedException e) {
                        return;
                    }
                }
                buf = latest;
                latest = null;
            }
            if (buf == null) continue;
            opt.inBitmap = reuse;
            Bitmap bmp;
            try {
                bmp = BitmapFactory.decodeByteArray(buf, 0, buf.length, opt);
            } catch (IllegalArgumentException e) {  // size changed: cannot reuse
                opt.inBitmap = null;
                bmp = BitmapFactory.decodeByteArray(buf, 0, buf.length, opt);
            }
            if (bmp == null) continue;
            reuse = bmp;
            synchronized (surfaceLock) {
                if (!surfaceValid) continue;
                if (bmp.getWidth() != surfW || bmp.getHeight() != surfH) {
                    final int w = bmp.getWidth(), hh = bmp.getHeight();
                    surfW = w;
                    surfH = hh;
                    final SurfaceHolder hd = holder;
                    runOnUiThread(new Runnable() {   // compositor scales this to the screen for free
                        @Override
                        public void run() {
                            hd.setFixedSize(w, hh);
                        }
                    });
                    continue;
                }
                Canvas c = holder.lockCanvas();
                if (c == null) continue;
                c.drawBitmap(bmp, 0, 0, null);
                holder.unlockCanvasAndPost(c);
            }
        }
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent e) {
        if (keyCode == KeyEvent.KEYCODE_BACK) {
            finish();
            return true;
        }
        return super.onKeyDown(keyCode, e);
    }

    @Override
    protected void onDestroy() {
        stop();
        super.onDestroy();
    }
}
