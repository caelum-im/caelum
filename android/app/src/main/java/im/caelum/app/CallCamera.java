// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.hardware.display.DisplayManager;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.util.Size;
import android.view.Display;

import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.Collections;

/**
 * The camera of a call, whose pictures go to the Rust library. The front one
 * at first; {@link #turn} changes between that and the back one.
 */
public final class CallCamera {
    private static final String TAG = BuildConfig.FLAVOR;
    /** Calls send no larger pictures. */
    private static final int WANT_PIXELS = 1280 * 720;

    private static CallCamera current;
    /** The user turned to the back camera. */
    private static boolean back;

    private final long id;
    private final CameraManager manager;
    private final Display display;
    private final HandlerThread thread = new HandlerThread("caelum-call-camera");
    private final Handler handler;

    // Only on the thread.
    private boolean closed;
    private CameraDevice camera;
    private ImageReader reader;
    private int sensorOrientation;
    private boolean front;

    private CallCamera(Context context, long id) {
        this.id = id;
        manager = context.getSystemService(CameraManager.class);
        display = context.getSystemService(DisplayManager.class)
                .getDisplay(Display.DEFAULT_DISPLAY);
        thread.start();
        handler = new Handler(thread.getLooper());
    }

    /**
     * A picture: brightness, then two colors at half the size whose samples
     * are {@code colorStep} bytes apart, to be turned clockwise by
     * {@code turn} degrees. {@code front} says which camera it is of.
     */
    private static native void picture(long id, ByteBuffer y, ByteBuffer u, ByteBuffer v,
            int width, int height, int yStride, int colorStride, int colorStep, int turn,
            boolean front);

    /** There are no more pictures. */
    private static native void lost(long id);

    /**
     * Turns the camera on, once the user allowed it; null, or what to tell
     * them. Its pictures go by the number until {@link #close}.
     */
    public static String open(long id) {
        Context context = MainActivity.appContext();
        if (context == null) return "The app is not ready. Try again.";
        if (!Calls.await(Manifest.permission.CAMERA)) {
            return BuildConfig.NAME + " is not allowed to use the camera. "
                    + "You can allow that in Android's settings for the app.";
        }
        CallCamera camera = new CallCamera(context, id);
        synchronized (CallCamera.class) {
            current = camera;
        }
        camera.handler.post(camera::start);
        return null;
    }

    public static synchronized void close(long id) {
        if (current == null || current.id != id) return;
        CallCamera camera = current;
        current = null;
        camera.handler.post(() -> {
            camera.closed = true;
            camera.stop();
            camera.thread.quitSafely();
        });
    }

    /** Uses the camera on the other side from now on. */
    public static synchronized void turn() {
        back = !back;
        CallCamera camera = current;
        if (camera == null) return;
        camera.handler.post(() -> {
            camera.stop();
            camera.start();
        });
    }

    /** Whether there is one on each side. */
    public static boolean both() {
        Context context = MainActivity.appContext();
        if (context == null) return false;
        CameraManager manager = context.getSystemService(CameraManager.class);
        try {
            boolean[] sides = new boolean[2];
            for (String one : manager.getCameraIdList()) {
                Integer facing = manager.getCameraCharacteristics(one)
                        .get(CameraCharacteristics.LENS_FACING);
                if (facing == null) continue;
                sides[0] |= facing == CameraCharacteristics.LENS_FACING_FRONT;
                sides[1] |= facing == CameraCharacteristics.LENS_FACING_BACK;
            }
            return sides[0] && sides[1];
        } catch (CameraAccessException | RuntimeException e) {
            Log.w(TAG, "cannot look for cameras", e);
            return false;
        }
    }

    private static synchronized int wantedSide() {
        return back ? CameraCharacteristics.LENS_FACING_BACK
                : CameraCharacteristics.LENS_FACING_FRONT;
    }

    /** Only once the user allowed it. */
    @SuppressLint("MissingPermission")
    private void start() {
        if (closed) return;
        try {
            String chosen = null;
            int wanted = wantedSide();
            for (String one : manager.getCameraIdList()) {
                Integer facing = manager.getCameraCharacteristics(one)
                        .get(CameraCharacteristics.LENS_FACING);
                boolean fits = facing != null && facing == wanted;
                if (chosen == null || fits) chosen = one;
                // The first of a side is its main one.
                if (fits) break;
            }
            if (chosen == null) {
                Log.w(TAG, "a call has no camera");
                lost(id);
                return;
            }
            CameraCharacteristics about = manager.getCameraCharacteristics(chosen);
            Integer orientation = about.get(CameraCharacteristics.SENSOR_ORIENTATION);
            sensorOrientation = orientation == null ? 0 : orientation;
            Integer facing = about.get(CameraCharacteristics.LENS_FACING);
            front = facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT;
            StreamConfigurationMap map =
                    about.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
            Size size = pickSize(map.getOutputSizes(ImageFormat.YUV_420_888));
            ImageReader images = ImageReader.newInstance(
                    size.getWidth(), size.getHeight(), ImageFormat.YUV_420_888, 3);
            images.setOnImageAvailableListener(this::pass, handler);
            reader = images;
            manager.openCamera(chosen, new CameraDevice.StateCallback() {
                @Override public void onOpened(CameraDevice device) {
                    if (reader != images) {
                        // It was closed or turned meanwhile.
                        device.close();
                        return;
                    }
                    camera = device;
                    film(device, images);
                }

                @Override public void onDisconnected(CameraDevice device) {
                    device.close();
                    if (camera == device) fails("another app took the camera");
                }

                @Override public void onError(CameraDevice device, int error) {
                    device.close();
                    if (camera == device || camera == null && reader == images) {
                        fails("the camera failed: " + error);
                    }
                }
            }, handler);
        } catch (CameraAccessException | RuntimeException e) {
            Log.w(TAG, "cannot open the camera", e);
            fails("the camera does not open");
        }
    }

    /** The one closest to {@link #WANT_PIXELS}. */
    private static Size pickSize(Size[] sizes) {
        return Arrays.stream(sizes)
                .min((a, b) -> Long.compare(
                        Math.abs((long) a.getWidth() * a.getHeight() - WANT_PIXELS),
                        Math.abs((long) b.getWidth() * b.getHeight() - WANT_PIXELS)))
                .orElse(new Size(640, 480));
    }

    @SuppressWarnings("deprecation")
    private void film(CameraDevice device, ImageReader images) {
        try {
            CaptureRequest.Builder request =
                    device.createCaptureRequest(CameraDevice.TEMPLATE_RECORD);
            request.addTarget(images.getSurface());
            CaptureRequest repeating = request.build();
            device.createCaptureSession(Collections.singletonList(images.getSurface()),
                    new CameraCaptureSession.StateCallback() {
                        @Override public void onConfigured(CameraCaptureSession session) {
                            if (camera != device) return;
                            try {
                                session.setRepeatingRequest(repeating, null, handler);
                            } catch (CameraAccessException | IllegalStateException e) {
                                Log.w(TAG, "cannot film", e);
                                fails("the camera does not start");
                            }
                        }

                        @Override public void onConfigureFailed(CameraCaptureSession session) {
                            if (camera == device) fails("the camera does not start");
                        }
                    }, handler);
        } catch (CameraAccessException | RuntimeException e) {
            Log.w(TAG, "cannot film", e);
            fails("the camera does not start");
        }
    }

    private void pass(ImageReader images) {
        try (Image image = images.acquireLatestImage()) {
            if (image == null || closed) return;
            Image.Plane[] planes = image.getPlanes();
            int rotation = display.getRotation() * 90;
            int turn = (sensorOrientation + (front ? rotation : 360 - rotation)) % 360;
            picture(id, planes[0].getBuffer(), planes[1].getBuffer(), planes[2].getBuffer(),
                    image.getWidth(), image.getHeight(), planes[0].getRowStride(),
                    planes[1].getRowStride(), planes[1].getPixelStride(), turn, front);
        } catch (IllegalStateException e) {
            // The reader closed.
        }
    }

    private void fails(String why) {
        Log.w(TAG, "a call: " + why);
        stop();
        lost(id);
    }

    private void stop() {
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
