package org.example;

public class Outer implements Runnable {
  private static native long make(int x);

  static class Inner {
    public native void draw_it(String s);
  }

  // native void commented();

  public void run() {
    make(1);
  }
}
