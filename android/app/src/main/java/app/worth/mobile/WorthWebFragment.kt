package app.worth.mobile

import android.os.Bundle
import android.view.View
import dev.hotwire.core.turbo.errors.HttpError
import dev.hotwire.core.turbo.errors.VisitError
import dev.hotwire.navigation.destinations.HotwireDestinationDeepLink
import dev.hotwire.navigation.fragments.HotwireWebFragment

@HotwireDestinationDeepLink(uri = "hotwire://fragment/worth")
class WorthWebFragment : HotwireWebFragment() {
    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        super.onViewCreated(view, savedInstanceState)
        toolbarForNavigation()?.apply {
            inflateMenu(R.menu.navigation)
            setOnMenuItemClickListener { item ->
                when (item.itemId) {
                    R.id.refresh -> { refresh(true); true }
                    R.id.open_browser -> { BrowserLauncher.open(requireContext(), location); true }
                    else -> false
                }
            }
        }
    }

    override fun onVisitErrorReceived(location: String, error: VisitError) {
        // Worth renders an editable form and inline feedback for HTTP 422.
        // A native retry view would cover that form and intercept taps.
        if (error == HttpError.ClientError.UnprocessableEntity) return
        super.onVisitErrorReceived(location, error)
    }

    override fun createErrorView(error: VisitError): View =
        layoutInflater.inflate(R.layout.connection_error, hotwireView, false).apply {
            findViewById<View>(R.id.retry).setOnClickListener { refresh(true) }
        }
}
