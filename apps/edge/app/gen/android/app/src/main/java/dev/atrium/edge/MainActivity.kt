package dev.atrium.edge

import android.os.Bundle
import android.view.View
import androidx.activity.enableEdgeToEdge
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import dev.atrium.edge.widget.WidgetBridge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    // The Today widget is drawn again whenever the app's Rust side asks.
    WidgetBridge.watch(this)
    // Edge to edge, the keyboard no longer resizes the window, so bottom
    // sheets and inputs would sit under it. Lift the web view above the
    // keyboard; while it shows, the gesture bar's inset is not needed too.
    val root = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
      val ime = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
      v.setPadding(0, 0, 0, ime)
      if (ime == 0) insets
      else WindowInsetsCompat.Builder(insets)
        .setInsets(WindowInsetsCompat.Type.ime(), Insets.NONE)
        .setInsets(WindowInsetsCompat.Type.navigationBars(), Insets.NONE)
        .build()
    }
  }
}
