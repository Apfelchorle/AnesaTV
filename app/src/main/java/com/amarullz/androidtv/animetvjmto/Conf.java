package com.amarullz.androidtv.animetvjmto;

/** Constants shared by the torrent-only Android shell. */
public final class Conf {
  public static final String DOMAIN = "1.1.1.1";

  public static final String USER_AGENT =
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, " +
      "like Gecko) Chrome/133.0.0.0 Safari/537.36 Edg/133.0.0.0";

  private Conf() {}

  public static String getDomain() {
    return DOMAIN;
  }
}
