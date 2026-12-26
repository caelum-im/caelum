// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.util.Size;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.WindowInsets;
import android.widget.FrameLayout;
import android.widget.TextView;

import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Scans Matrix sign-in and verification codes with the back camera. Frames' brightness goes to
 * {@link #decode}, which reads codes in Rust; the first code read, or
 * nothing when the user leaves, goes to {@link #scanned}. Opened with
 * {@link #open}.
 */
public final class QrScanActivity extends Activity {
    private static final String TAG = BuildConfig.FLAVOR;
    private static final int PERMISSION_REQUEST = 8;
    /** About the size of a 720p frame: enough for a code on a screen. */
    private static final int WANT_PIXELS = 1280 * 720;

    private TextureView preview;
    private TextView hint;
    private HandlerThread thread;
    private Handler handler;
    private CameraDevice camera;
    private CameraCaptureSession session;
    private ImageReader reader;
    private Size size;
    private int sensorOrientation;
    /** The result went to Rust: a code, or that the user left. */
    private final AtomicBoolean delivered = new AtomicBoolean();
    /** A frame is being read; later frames are dropped meanwhile. */
    private final AtomicBoolean decoding = new AtomicBoolean();

    /** Reads a QR code from a frame's brightness: its bytes, or null. */
    private static native byte[] decode(byte[] luma, int width, int height, int rowStride);

    /** Hands Rust the code read, or null when the user left without one. */
    private static native void scanned(byte[] code);

    /** Opens the scanner; null, or what went wrong. Called from Rust. */
    public static String open() {
        MainActivity activity = MainActivity.current();
        if (activity == null) return BuildConfig.NAME + " is not ready";
        if (!activity.getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            return "This device has no camera to scan with";
        }
        activity.runOnUiThread(
                () -> activity.startActivity(new Intent(activity, QrScanActivity.class)));
        return null;
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        preview = new TextureView(this);
        root.addView(preview, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        hint = new TextView(this);
        hint.setText("Point the camera at the QR code the other device shows.");
        hint.setTextColor(Color.WHITE);
        hint.setTextSize(16);
        hint.setGravity(Gravity.CENTER);
        hint.setBackgroundColor(0x99000000);
        int pad = (int) (16 * getResources().getDisplayMetrics().density);
        hint.setPadding(pad, pad, pad, pad);
        FrameLayout.LayoutParams hintLayout = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM);
        root.addView(hint, hintLayout);
        // Keep the hint above the navigation bar.
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            int bottom = Build.VERSION.SDK_INT >= 30
                    ? insets.getInsets(WindowInsets.Type.systemBars()).bottom
                    : insets.getSystemWindowInsetBottom();
            hint.setPadding(pad, pad, pad, pad + bottom);
            return insets;
        });
        setContentView(root);
        preview.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture texture, int w, int h) {
                startIfAllowed();
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int w, int h) {
                fitPreview();
            }

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture texture) {}
        });
    }

    @Override
    protected void onResume() {
        super.onResume();
        thread = new HandlerThread("caelum-camera");
        thread.start();
        handler = new Handler(thread.getLooper());
        if (preview.isAvailable()) startIfAllowed();
    }

    @Override
    protected void onPause() {
        closeCamera();
        if (thread != null) {
            thread.quitSafely();
            thread = null;
            handler = null;
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        // Leaving without a code still answers, so Rust stops waiting.
        if (isFinishing()) deliver(null);
        super.onDestroy();
    }

    private void startIfAllowed() {
        if (camera != null || handler == null) return;
        if (checkSelfPermission(Manifest.permission.CAMERA)
                != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, PERMISSION_REQUEST);
            return;
        }
        try {
            openCamera();
        } catch (CameraAccessException | RuntimeException e) {
            Log.w(TAG, "cannot open the camera", e);
            hint.setText("The camera does not open: " + e.getMessage());
        }
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        if (request != PERMISSION_REQUEST) return;
        if (results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED) {
            if (preview.isAvailable()) startIfAllowed();
        } else {
            hint.setText(BuildConfig.NAME + " may not use the camera. Allow it in the app's settings to "
                    + "scan a QR code.");
        }
    }

    private void openCamera() throws CameraAccessException {
        CameraManager manager = (CameraManager) getSystemService(Context.CAMERA_SERVICE);
        String chosen = null;
        for (String id : manager.getCameraIdList()) {
            CameraCharacteristics c = manager.getCameraCharacteristics(id);
            Integer facing = c.get(CameraCharacteristics.LENS_FACING);
            if (chosen == null || (facing != null
                    && facing == CameraCharacteristics.LENS_FACING_BACK)) {
                chosen = id;
            }
        }
        if (chosen == null) {
            hint.setText("This device has no camera to scan with.");
            return;
        }
        CameraCharacteristics c = manager.getCameraCharacteristics(chosen);
        Integer orientation = c.get(CameraCharacteristics.SENSOR_ORIENTATION);
        sensorOrientation = orientation == null ? 0 : orientation;
        StreamConfigurationMap map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        size = pickSize(map.getOutputSizes(ImageFormat.YUV_420_888));
        reader = ImageReader.newInstance(size.getWidth(), size.getHeight(),
                ImageFormat.YUV_420_888, 2);
        reader.setOnImageAvailableListener(this::onFrame, handler);
        fitPreview();
        manager.openCamera(chosen, new CameraDevice.StateCallback() {
            @Override
            public void onOpened(CameraDevice device) {
                camera = device;
                startSession();
            }

            @Override
            public void onDisconnected(CameraDevice device) {
                device.close();
                if (camera == device) camera = null;
            }

            @Override
            public void onError(CameraDevice device, int error) {
                Log.w(TAG, "camera error " + error);
                device.close();
                if (camera == device) camera = null;
                runOnUiThread(() -> hint.setText("The camera stopped working."));
            }
        }, handler);
    }

    /** The output size closest to {@link #WANT_PIXELS}. */
    private static Size pickSize(Size[] sizes) {
        return Arrays.stream(sizes)
                .min((a, b) -> Long.compare(
                        Math.abs((long) a.getWidth() * a.getHeight() - WANT_PIXELS),
                        Math.abs((long) b.getWidth() * b.getHeight() - WANT_PIXELS)))
                .orElse(new Size(640, 480));
    }

    private void startSession() {
        SurfaceTexture texture = preview.getSurfaceTexture();
        if (camera == null || texture == null) return;
        texture.setDefaultBufferSize(size.getWidth(), size.getHeight());
        Surface shown = new Surface(texture);
        Surface frames = reader.getSurface();
        try {
            CaptureRequest.Builder request =
                    camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(shown);
            request.addTarget(frames);
            request.set(CaptureRequest.CONTROL_AF_MODE,
                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
            CaptureRequest repeating = request.build();
            camera.createCaptureSession(Arrays.asList(shown, frames),
                    new CameraCaptureSession.StateCallback() {
                        @Override
                        public void onConfigured(CameraCaptureSession configured) {
                            if (camera == null) return;
                            session = configured;
                            try {
                                configured.setRepeatingRequest(repeating, null, handler);
                            } catch (CameraAccessException | IllegalStateException e) {
                                Log.w(TAG, "cannot start the preview", e);
                            }
                        }

                        @Override
                        public void onConfigureFailed(CameraCaptureSession failed) {
                            runOnUiThread(() -> hint.setText("The camera does not start."));
                        }
                    }, handler);
        } catch (CameraAccessException | IllegalStateException e) {
            Log.w(TAG, "cannot start the camera", e);
        }
    }

    /** Reads one frame's brightness, unless one is being read already. */
    private void onFrame(ImageReader frames) {
        if (delivered.get() || !decoding.compareAndSet(false, true)) {
            dropFrame(frames);
            return;
        }
        int width;
        int height;
        int stride;
        byte[] bytes;
        // The reader closes on the UI thread when the activity pauses.
        try (Image image = frames.acquireLatestImage()) {
            if (image == null) {
                decoding.set(false);
                return;
            }
            width = image.getWidth();
            height = image.getHeight();
            Image.Plane luma = image.getPlanes()[0];
            stride = luma.getRowStride();
            ByteBuffer buffer = luma.getBuffer();
            bytes = new byte[buffer.remaining()];
            buffer.get(bytes);
        } catch (IllegalStateException e) {
            decoding.set(false);
            return;
        }
        try {
            byte[] code = decode(bytes, width, height, stride);
            if (code != null && deliver(code)) runOnUiThread(this::finish);
        } finally {
            decoding.set(false);
        }
    }

    private static void dropFrame(ImageReader frames) {
        try (Image image = frames.acquireLatestImage()) {
            // Closed unread.
        } catch (IllegalStateException e) {
            // The reader closed.
        }
    }

    /** Hands Rust the result once; true if this call did. */
    private boolean deliver(byte[] code) {
        if (!delivered.compareAndSet(false, true)) return false;
        scanned(code);
        return true;
    }

    /**
     * Scales and turns the preview so the camera's picture fills the
     * screen upright without stretching.
     */
    private void fitPreview() {
        if (size == null) return;
        int viewWidth = preview.getWidth();
        int viewHeight = preview.getHeight();
        if (viewWidth == 0 || viewHeight == 0) return;
        int rotation = getWindowManager().getDefaultDisplay().getRotation();
        int degrees = rotation * 90;
        // How far the picture turns on screen: the sensor's mounting less
        // the display's rotation.
        int turn = (sensorOrientation - degrees + 360) % 360;
        boolean sideways = turn == 90 || turn == 270;
        float pictureWidth = sideways ? size.getHeight() : size.getWidth();
        float pictureHeight = sideways ? size.getWidth() : size.getHeight();
        float scale = Math.max(viewWidth / pictureWidth, viewHeight / pictureHeight);
        Matrix matrix = new Matrix();
        RectF view = new RectF(0, 0, viewWidth, viewHeight);
        float cx = view.centerX();
        float cy = view.centerY();
        if (rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270) {
            // The texture already turns the picture for the natural
            // orientation; turn it back for the display.
            RectF buffer = new RectF(0, 0, size.getHeight(), size.getWidth());
            buffer.offset(cx - buffer.centerX(), cy - buffer.centerY());
            matrix.setRectToRect(view, buffer, Matrix.ScaleToFit.FILL);
            float fill = Math.max((float) viewHeight / size.getHeight(),
                    (float) viewWidth / size.getWidth());
            matrix.postScale(fill, fill, cx, cy);
            matrix.postRotate(90 * (rotation - 2), cx, cy);
        } else {
            matrix.setScale(pictureWidth * scale / viewWidth, pictureHeight * scale / viewHeight,
                    cx, cy);
            if (rotation == Surface.ROTATION_180) matrix.postRotate(180, cx, cy);
        }
        preview.setTransform(matrix);
    }

    private void closeCamera() {
        if (session != null) {
            session.close();
            session = null;
        }
        if (camera != null) {
            camera.close();
            camera = null;
        }
        if (reader != null) {
            reader.close();
            reader = null;
        }
    }
}
