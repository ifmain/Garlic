package org.garlic.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.hardware.Camera;
import android.os.Bundle;
import android.view.Gravity;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import com.google.zxing.BinaryBitmap;
import com.google.zxing.DecodeHintType;
import com.google.zxing.PlanarYUVLuminanceSource;
import com.google.zxing.ReaderException;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;

import java.io.IOException;
import java.util.Collections;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

@SuppressWarnings("deprecation")
public final class PairingScanner extends Activity implements SurfaceHolder.Callback {
    static final String CODE = "pairing_code";
    private static final int CAMERA_PERMISSION = 1;
    private final ExecutorService decoder = Executors.newSingleThreadExecutor();
    private Camera camera;
    private SurfaceView preview;
    private FrameLayout viewport;
    private boolean resumed;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().setStatusBarColor(Color.BLACK);
        getWindow().setNavigationBarColor(Color.BLACK);
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setBackgroundColor(Color.BLACK);
        layout.setOnApplyWindowInsetsListener((view, insets) -> {
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            }
            return insets;
        });
        TextView hint = new TextView(this);
        hint.setText("Наведите камеру на QR-код привязки");
        hint.setTextColor(Color.WHITE);
        hint.setTextSize(17);
        hint.setGravity(Gravity.CENTER);
        int padding = Math.round(16 * getResources().getDisplayMetrics().density);
        hint.setPadding(padding, padding, padding, padding);
        layout.addView(hint);
        viewport = new FrameLayout(this);
        preview = new SurfaceView(this);
        viewport.addView(preview, new FrameLayout.LayoutParams(-1, -1, Gravity.CENTER));
        layout.addView(viewport, new LinearLayout.LayoutParams(-1, 0, 1));
        Button cancel = new Button(this);
        cancel.setText("Отмена");
        cancel.setOnClickListener(v -> finish());
        layout.addView(cancel);
        setContentView(layout);
        preview.getHolder().addCallback(this);
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.CAMERA}, CAMERA_PERMISSION);
        }
    }

    @Override public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        if (request != CAMERA_PERMISSION) return;
        if (results.length == 0 || results[0] != PackageManager.PERMISSION_GRANTED) {
            fail("Для сканирования разрешите камеру или выберите фото с QR-кодом.");
        } else {
            openCamera();
        }
    }

    @Override protected void onResume() {
        super.onResume();
        resumed = true;
        openCamera();
    }

    @Override protected void onPause() {
        resumed = false;
        closeCamera();
        super.onPause();
    }

    @Override protected void onDestroy() {
        decoder.shutdownNow();
        super.onDestroy();
    }

    @Override public void surfaceCreated(SurfaceHolder holder) { openCamera(); }
    @Override public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {}
    @Override public void surfaceDestroyed(SurfaceHolder holder) { closeCamera(); }

    private void openCamera() {
        if (camera != null || !resumed || isFinishing() || !preview.getHolder().getSurface().isValid()
                || checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) return;
        Camera.CameraInfo info = new Camera.CameraInfo();
        int cameraId = 0;
        int count = Camera.getNumberOfCameras();
        if (count == 0) { fail("Камера недоступна. Выберите фото с QR-кодом."); return; }
        try {
            for (int id = 0; id < count; id++) {
                Camera.getCameraInfo(id, info);
                if (info.facing == Camera.CameraInfo.CAMERA_FACING_BACK) { cameraId = id; break; }
            }
            Camera.getCameraInfo(cameraId, info);
            Camera opened = Camera.open(cameraId);
            camera = opened;
            Camera.Parameters parameters = opened.getParameters();
            parameters.setPreviewFormat(ImageFormat.NV21);
            Camera.Size size = parameters.getPreviewSize();
            for (Camera.Size candidate : parameters.getSupportedPreviewSizes()) {
                if (Math.abs(candidate.width * candidate.height - 921600)
                        < Math.abs(size.width * size.height - 921600)) size = candidate;
            }
            parameters.setPreviewSize(size.width, size.height);
            if (parameters.getSupportedFocusModes().contains(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE)) {
                parameters.setFocusMode(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE);
            }
            opened.setParameters(parameters);
            int angle = getWindowManager().getDefaultDisplay().getRotation() * 90;
            int orientation = info.facing == Camera.CameraInfo.CAMERA_FACING_FRONT
                ? (720 - info.orientation - angle) % 360 : (info.orientation - angle + 360) % 360;
            opened.setDisplayOrientation(orientation);
            int width = size.width, height = size.height;
            int previewWidth = orientation % 180 == 0 ? width : height;
            int previewHeight = orientation % 180 == 0 ? height : width;
            viewport.post(() -> {
                double scale = Math.min(viewport.getWidth() / (double) previewWidth, viewport.getHeight() / (double) previewHeight);
                if (scale > 0) preview.setLayoutParams(new FrameLayout.LayoutParams(
                    (int) (previewWidth * scale), (int) (previewHeight * scale), Gravity.CENTER));
            });
            opened.setPreviewDisplay(preview.getHolder());
            opened.startPreview();
            readFrame(opened, width, height);
        } catch (IOException | RuntimeException error) {
            closeCamera();
            fail("Не удалось запустить камеру. Выберите фото с QR-кодом.");
        }
    }

    private void readFrame(Camera source, int width, int height) {
        if (camera != source || !resumed) return;
        source.setOneShotPreviewCallback((data, from) -> {
            if (camera != from || data == null || decoder.isShutdown()) return;
            decoder.execute(() -> {
                String code = null;
                try {
                    PlanarYUVLuminanceSource luminance = new PlanarYUVLuminanceSource(data, width, height, 0, 0, width, height, false);
                    code = decode(new BinaryBitmap(new HybridBinarizer(luminance)));
                } catch (ReaderException | IllegalArgumentException ignored) {}
                String scanned = code;
                preview.postDelayed(() -> {
                    if (camera != from || !resumed || isFinishing()) return;
                    if (scanned == null) readFrame(from, width, height);
                    else {
                        setResult(RESULT_OK, new Intent().putExtra(CODE, scanned));
                        finish();
                    }
                }, 120);
            });
        });
    }

    static String decode(BinaryBitmap bitmap) throws ReaderException {
        String text = new QRCodeReader().decode(bitmap,
            Collections.singletonMap(DecodeHintType.TRY_HARDER, Boolean.TRUE)).getText().trim();
        return text.startsWith("garlic:pair:v1:") && text.length() <= 256 ? text : null;
    }

    private void closeCamera() {
        Camera opened = camera;
        camera = null;
        if (opened != null) opened.release();
    }

    private void fail(String message) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show();
        finish();
    }
}
