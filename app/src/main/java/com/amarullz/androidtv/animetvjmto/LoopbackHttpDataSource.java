package com.amarullz.androidtv.animetvjmto;

import android.net.Uri;
import androidx.media3.common.C;
import androidx.media3.common.PlaybackException;
import androidx.media3.common.util.UnstableApi;
import androidx.media3.datasource.BaseDataSource;
import androidx.media3.datasource.DataSpec;
import androidx.media3.datasource.HttpDataSource;

import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Minimal HTTP data source for the pinned loopback torrent stream.
 *
 * Unlike DefaultHttpDataSource this never follows redirects (even same-
 * protocol ones), re-validates the URL before every open, sends no ambient
 * cookies/credentials and keeps request headers under our control.
 */
@UnstableApi
final class LoopbackHttpDataSource extends BaseDataSource implements HttpDataSource {
  static final class Factory implements HttpDataSource.Factory {
    private final String userAgent;
    private final int connectTimeoutMs;
    private final int readTimeoutMs;
    private final Map<String, String> defaultRequestProperties = new HashMap<>();

    Factory(String userAgent, int connectTimeoutMs, int readTimeoutMs) {
      this.userAgent = userAgent;
      this.connectTimeoutMs = connectTimeoutMs;
      this.readTimeoutMs = readTimeoutMs;
    }

    @Override
    public HttpDataSource createDataSource() {
      return new LoopbackHttpDataSource(
          userAgent, connectTimeoutMs, readTimeoutMs, defaultRequestProperties);
    }

    @Override
    public HttpDataSource.Factory setDefaultRequestProperties(
        Map<String, String> properties) {
      defaultRequestProperties.clear();
      if (properties != null) {
        for (Map.Entry<String, String> entry : properties.entrySet()) {
          if (entry.getKey() != null && entry.getValue() != null) {
            defaultRequestProperties.put(entry.getKey(), entry.getValue());
          }
        }
      }
      return this;
    }
  }

  private final String userAgent;
  private final int connectTimeoutMs;
  private final int readTimeoutMs;
  private final Map<String, String> defaultRequestProperties;
  private final Map<String, String> requestProperties = new HashMap<>();

  private HttpURLConnection connection;
  private InputStream inputStream;
  private DataSpec dataSpec;
  private Uri uri;
  private long bytesToRead = C.LENGTH_UNSET;
  private int responseCode = -1;
  private boolean opened;

  private LoopbackHttpDataSource(
      String userAgent,
      int connectTimeoutMs,
      int readTimeoutMs,
      Map<String, String> defaultRequestProperties) {
    super(true);
    this.userAgent = userAgent;
    this.connectTimeoutMs = connectTimeoutMs;
    this.readTimeoutMs = readTimeoutMs;
    this.defaultRequestProperties = new HashMap<>(defaultRequestProperties);
  }

  private static boolean isSafeHeader(String name, String value) {
    if (name == null || value == null || name.isEmpty() || name.length() > 128
        || value.length() > 4096) {
      return false;
    }
    for (int i = 0; i < name.length(); i++) {
      char c = name.charAt(i);
      if (c <= 0x20 || c >= 0x7f || c == ':') return false;
    }
    for (int i = 0; i < value.length(); i++) {
      char c = value.charAt(i);
      if (c == '\r' || c == '\n' || c == '\0') return false;
    }
    String lower = name.toLowerCase(Locale.ROOT);
    return !lower.equals("host") && !lower.equals("cookie") && !lower.equals("cookie2")
        && !lower.equals("authorization") && !lower.equals("proxy-authorization")
        && !lower.equals("connection") && !lower.equals("content-length")
        && !lower.equals("range") && !lower.equals("accept-encoding");
  }

  private static long parseContentLength(String raw) {
    if (raw == null) return C.LENGTH_UNSET;
    try {
      long value = Long.parseLong(raw.trim());
      return value >= 0 ? value : C.LENGTH_UNSET;
    } catch (NumberFormatException e) {
      return C.LENGTH_UNSET;
    }
  }

  private static Map<String, List<String>> copyResponseHeaders(HttpURLConnection conn) {
    if (conn == null) return Collections.emptyMap();
    Map<String, List<String>> raw;
    try {
      raw = conn.getHeaderFields();
    } catch (Throwable t) {
      return Collections.emptyMap();
    }
    if (raw == null) return Collections.emptyMap();
    Map<String, List<String>> out = new HashMap<>();
    for (Map.Entry<String, List<String>> entry : raw.entrySet()) {
      if (entry.getKey() != null && entry.getValue() != null) {
        out.put(entry.getKey(), entry.getValue());
      }
    }
    return out;
  }

  private void closeConnectionQuietly() {
    HttpURLConnection conn = connection;
    connection = null;
    if (conn != null) {
      try {
        conn.disconnect();
      } catch (Throwable ignored) {}
    }
  }

  private HttpDataSourceException openError(String message, int errorCode) {
    return new HttpDataSource.HttpDataSourceException(
        message, dataSpec, errorCode, HttpDataSource.HttpDataSourceException.TYPE_OPEN);
  }

  @Override
  public long open(DataSpec dataSpec) throws HttpDataSourceException {
    if (dataSpec == null) {
      throw new HttpDataSource.HttpDataSourceException(
          "Missing data spec", null, HttpDataSource.HttpDataSourceException.TYPE_OPEN);
    }
    this.dataSpec = dataSpec;
    this.bytesToRead = C.LENGTH_UNSET;
    this.responseCode = -1;
    this.uri = null;
    transferInitializing(dataSpec);
    closeConnectionQuietly();
    if (dataSpec.httpMethod != DataSpec.HTTP_METHOD_GET) {
      throw openError("Unsupported HTTP method",
          PlaybackException.ERROR_CODE_IO_UNSPECIFIED);
    }
    if (!AnimeView.isAllowedVideoUrl(dataSpec.uri.toString())) {
      throw openError("Blocked stream URL",
          PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED);
    }
    if (dataSpec.position < 0) {
      throw openError("Invalid stream position",
          PlaybackException.ERROR_CODE_IO_UNSPECIFIED);
    }
    this.uri = dataSpec.uri;
    if (dataSpec.length == 0) {
      this.bytesToRead = 0;
      this.responseCode = 200;
      this.opened = true;
      transferStarted(dataSpec);
      return 0;
    }

    String range;
    if (dataSpec.length == C.LENGTH_UNSET) {
      range = "bytes=" + dataSpec.position + "-";
    } else {
      long end = dataSpec.position + dataSpec.length - 1;
      if (end < dataSpec.position) {
        throw openError("Invalid stream range",
            PlaybackException.ERROR_CODE_IO_UNSPECIFIED);
      }
      range = "bytes=" + dataSpec.position + "-" + end;
    }

    HttpURLConnection conn = null;
    String responseMessage;
    try {
      URL url = new URL(dataSpec.uri.toString());
      conn = (HttpURLConnection) url.openConnection();
      this.connection = conn;
      conn.setInstanceFollowRedirects(false);
      conn.setConnectTimeout(connectTimeoutMs);
      conn.setReadTimeout(readTimeoutMs);
      conn.setRequestMethod("GET");
      conn.setUseCaches(false);
      conn.setDoOutput(false);
      conn.setDoInput(true);
      conn.setRequestProperty("Accept-Encoding", "identity");
      if (userAgent != null) {
        conn.setRequestProperty("User-Agent", userAgent);
      }
      Map<String, String> headers = new HashMap<>(defaultRequestProperties);
      headers.putAll(requestProperties);
      if (dataSpec.httpRequestHeaders != null) {
        headers.putAll(dataSpec.httpRequestHeaders);
      }
      for (Map.Entry<String, String> entry : headers.entrySet()) {
        if (isSafeHeader(entry.getKey(), entry.getValue())) {
          conn.setRequestProperty(entry.getKey(), entry.getValue());
        }
      }
      conn.setRequestProperty("Range", range);
      responseCode = conn.getResponseCode();
      responseMessage = conn.getResponseMessage();
    } catch (IOException e) {
      closeConnectionQuietly();
      throw HttpDataSource.HttpDataSourceException.createForIOException(
          e, dataSpec, HttpDataSource.HttpDataSourceException.TYPE_OPEN);
    } catch (RuntimeException e) {
      closeConnectionQuietly();
      throw openError("Invalid loopback stream connection",
          PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED);
    }

    if (responseCode != 200 && responseCode != 206) {
      Map<String, List<String>> headers = copyResponseHeaders(conn);
      String message = responseMessage != null ? responseMessage : "";
      closeConnectionQuietly();
      throw new HttpDataSource.InvalidResponseCodeException(
          responseCode, message, null, headers, dataSpec, new byte[0]);
    }
    if (responseCode == 200 && dataSpec.position != 0) {
      Map<String, List<String>> headers = copyResponseHeaders(conn);
      closeConnectionQuietly();
      throw new HttpDataSource.InvalidResponseCodeException(
          200, "Unexpected full response for ranged request", null, headers, dataSpec,
          new byte[0]);
    }

    String contentLengthHeader = null;
    try {
      contentLengthHeader = conn.getHeaderField("Content-Length");
    } catch (Throwable ignored) {}
    if (dataSpec.length != C.LENGTH_UNSET) {
      bytesToRead = dataSpec.length;
    } else {
      long contentLength = parseContentLength(contentLengthHeader);
      bytesToRead = contentLength >= 0 ? contentLength : C.LENGTH_UNSET;
    }

    try {
      inputStream = conn.getInputStream();
    } catch (IOException e) {
      closeConnectionQuietly();
      throw HttpDataSource.HttpDataSourceException.createForIOException(
          e, dataSpec, HttpDataSource.HttpDataSourceException.TYPE_OPEN);
    }

    opened = true;
    transferStarted(dataSpec);
    return bytesToRead;
  }

  @Override
  public int read(byte[] buffer, int offset, int length) throws HttpDataSourceException {
    if (length == 0) return 0;
    if (bytesToRead == 0) return C.RESULT_END_OF_INPUT;
    if (bytesToRead != C.LENGTH_UNSET) {
      long remaining = bytesToRead;
      if (remaining < length) {
        length = (int) remaining;
      }
    }
    InputStream in = inputStream;
    DataSpec spec = dataSpec;
    if (in == null || spec == null) {
      throw new HttpDataSource.HttpDataSourceException(
          "Stream is not open", spec, HttpDataSource.HttpDataSourceException.TYPE_READ);
    }
    int read;
    try {
      read = in.read(buffer, offset, length);
    } catch (IOException e) {
      throw HttpDataSource.HttpDataSourceException.createForIOException(
          e, spec, HttpDataSource.HttpDataSourceException.TYPE_READ);
    }
    if (read == -1) return C.RESULT_END_OF_INPUT;
    if (bytesToRead != C.LENGTH_UNSET) {
      bytesToRead -= read;
    }
    bytesTransferred(read);
    return read;
  }

  @Override
  public void close() throws HttpDataSourceException {
    HttpDataSourceException error = null;
    try {
      InputStream in = inputStream;
      inputStream = null;
      if (in != null) {
        try {
          in.close();
        } catch (IOException e) {
          if (dataSpec != null) {
            error = new HttpDataSource.HttpDataSourceException(
                e, dataSpec, PlaybackException.ERROR_CODE_IO_UNSPECIFIED,
                HttpDataSource.HttpDataSourceException.TYPE_CLOSE);
          }
        }
      }
    } finally {
      closeConnectionQuietly();
      if (opened) {
        opened = false;
        transferEnded();
      }
    }
    if (error != null) throw error;
  }

  @Override
  public Uri getUri() {
    return connection == null ? null : uri;
  }

  @Override
  public int getResponseCode() {
    return connection == null || responseCode <= 0 ? -1 : responseCode;
  }

  @Override
  public Map<String, List<String>> getResponseHeaders() {
    return connection == null ? Collections.emptyMap() : copyResponseHeaders(connection);
  }

  @Override
  public void setRequestProperty(String name, String value) {
    if (name == null || value == null) throw new NullPointerException();
    requestProperties.put(name, value);
  }

  @Override
  public void clearRequestProperty(String name) {
    if (name == null) throw new NullPointerException();
    requestProperties.remove(name);
  }

  @Override
  public void clearAllRequestProperties() {
    requestProperties.clear();
  }
}
