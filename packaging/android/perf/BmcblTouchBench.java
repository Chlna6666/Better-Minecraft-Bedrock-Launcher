import android.view.InputEvent;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.MotionEvent;
import java.lang.reflect.Method;
import java.util.Arrays;

/** ADB shell-only fixture, no data or actions outside the isolated smoke window. */
public final class BmcblTouchBench {
  static Object input; static Method inject; static int waitForFinish;
  static final MotionEvent.PointerProperties[] props = new MotionEvent.PointerProperties[2];
  static final MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[2];
  static Method displaySetter;
  static int display;
  static long dispatch(long down, int action, int count, float x, float y) throws Exception {
    for (int i = 0; i < count; i++) {
      coords[i].x = x + 42 * i;
      coords[i].y = y + 22 * i;
    }
    MotionEvent event = MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, count,
      props, coords, 0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
    try {
      displaySetter.invoke(event, display);
      long start = System.nanoTime();
      if (!(boolean) inject.invoke(input, event, waitForFinish)) throw new IllegalStateException("Input not accepted");
      return System.nanoTime() - start;
    } finally {
      event.recycle();
    }
  }
  public static void main(String[] args) throws Exception {
    display = Integer.parseInt(args[0]);
    int pointers = Integer.parseInt(args[1]);
    float x = Float.parseFloat(args[2]), from = Float.parseFloat(args[3]), to = Float.parseFloat(args[4]);
    if (pointers != 1 && pointers != 2) throw new IllegalArgumentException("1 or 2 contacts required");
    displaySetter = MotionEvent.class.getMethod("setDisplayId", int.class);
    Class<?> global = Class.forName("android.hardware.input.InputManagerGlobal");
    input = global.getMethod("getInstance").invoke(null);
    inject = global.getMethod("injectInputEvent", InputEvent.class, int.class);
    waitForFinish = Class.forName("android.hardware.input.InputManager").getField("INJECT_INPUT_EVENT_MODE_WAIT_FOR_FINISH").getInt(null);
    for (int i = 0; i < 2; i++) {
      props[i] = new MotionEvent.PointerProperties();
      props[i].id = i; props[i].toolType = MotionEvent.TOOL_TYPE_FINGER;
      coords[i] = new MotionEvent.PointerCoords();
      coords[i].pressure = 1f; coords[i].size = 0.1f;
    }
    long[] moves = new long[36];
    long down = SystemClock.uptimeMillis();
    dispatch(down, MotionEvent.ACTION_DOWN, 1, x, from);
    if (pointers == 2) dispatch(down, MotionEvent.ACTION_POINTER_DOWN | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), 2, x, from);
    long start = SystemClock.uptimeMillis();
    for (int i = 0; i < moves.length; i++) {
      long wait = start + (i+1) * 12 - SystemClock.uptimeMillis();
      if(wait > 0) SystemClock.sleep(wait);
      moves[i] = dispatch(down, MotionEvent.ACTION_MOVE, pointers, x, from + (to-from)*(i+1)/moves.length);
    }
    if (pointers == 2) dispatch(down, MotionEvent.ACTION_POINTER_UP | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), 2, x, to);
    dispatch(down, MotionEvent.ACTION_UP, 1, x, to);
    Arrays.sort(moves);
    System.out.printf("contacts=%d moves=%d injection_p50_ms=%.3f injection_p95_ms=%.3f\n",
      pointers, moves.length, moves[17]/1e6, moves[34]/1e6);
    System.out.flush();
    System.exit(0);
  }
}
