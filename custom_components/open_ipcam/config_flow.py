"""Setting up a camera, and checking it again when something changed."""

from __future__ import annotations

from collections.abc import Mapping
import logging
from typing import Any

import voluptuous as vol

from homeassistant.config_entries import ConfigFlow, ConfigFlowResult
from homeassistant.const import CONF_HOST, CONF_PASSWORD, CONF_PORT, CONF_USERNAME
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.selector import TextSelector, TextSelectorConfig, TextSelectorType

from .client import (
    CameraError,
    Client,
    NoPassword,
    NotEncrypted,
    NotProven,
    WrongPassword,
    fetch_fingerprint,
)
from .const import CONF_FINGERPRINT, DOMAIN

_LOGGER = logging.getLogger(__name__)

SECRET = TextSelector(TextSelectorConfig(type=TextSelectorType.PASSWORD))
LOGIN = {vol.Required(CONF_USERNAME): str, vol.Required(CONF_PASSWORD): SECRET}
CAMERA = vol.Schema(
    {
        vol.Required(CONF_HOST): str,
        vol.Required(CONF_PORT, default=8080): vol.All(vol.Coerce(int), vol.Range(1, 65535)),
        **LOGIN,
    }
)
ERRORS = {
    NotEncrypted: "not_encrypted",
    NoPassword: "no_password",
    NotProven: "not_proven",
    WrongPassword: "not_proven",
}


class OpenIPCamFlow(ConfigFlow, domain=DOMAIN):
    """Asks for address and login."""

    async def _check(self, given: Mapping[str, Any]) -> tuple[dict[str, Any], dict[str, Any], str | None]:
        """Data to keep, the camera's status, or an error.

        The login is sent only after the camera has proven that it knows it.
        """
        data = {**given, CONF_HOST: given[CONF_HOST].strip()}
        try:
            fingerprint = await fetch_fingerprint(data[CONF_HOST], data[CONF_PORT])
            client = Client(
                async_get_clientsession(self.hass),
                data[CONF_HOST],
                data[CONF_PORT],
                data[CONF_USERNAME],
                data[CONF_PASSWORD],
                fingerprint,
            )
            await client.verify()
            status = await client.status()
        except CameraError as err:
            _LOGGER.debug("Camera %s: %r", data[CONF_HOST], err)
            return {}, {}, ERRORS.get(type(err), "cannot_connect")
        if not status.get("device_id"):
            return {}, {}, "cannot_connect"
        return {**data, CONF_FINGERPRINT: fingerprint.hex()}, status, None

    async def async_step_user(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """Add a camera."""
        errors = {}
        if user_input:
            data, status, error = await self._check(user_input)
            if not error:
                await self.async_set_unique_id(status["device_id"])
                self._abort_if_unique_id_configured()
                return self.async_create_entry(title=status.get("name") or "Open IPCam", data=data)
            errors["base"] = error
        schema = self.add_suggested_values_to_schema(CAMERA, user_input)
        return self.async_show_form(step_id="user", data_schema=schema, errors=errors)

    async def async_step_reconfigure(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """A new address, for example."""
        entry = self._get_reconfigure_entry()
        return await self._again("reconfigure", CAMERA, entry, user_input)

    async def async_step_reauth(self, entry_data: Mapping[str, Any]) -> ConfigFlowResult:
        """Tell a changed certificate from a changed password."""
        try:
            seen = await fetch_fingerprint(entry_data[CONF_HOST], entry_data[CONF_PORT])
        except CameraError:
            return await self.async_step_reauth_confirm()
        if seen.hex() != entry_data[CONF_FINGERPRINT]:
            return await self.async_step_certificate_changed()
        return await self.async_step_reauth_confirm()

    async def async_step_reauth_confirm(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """The password has changed."""
        return await self._again("reauth_confirm", vol.Schema(LOGIN), self._get_reauth_entry(), user_input)

    async def async_step_certificate_changed(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """The app was reinstalled, or this is not the camera."""
        entry = self._get_reauth_entry()
        return await self._again("certificate_changed", vol.Schema(LOGIN), entry, user_input)

    async def _again(
        self, step: str, schema: vol.Schema, entry: Any, user_input: dict[str, Any] | None
    ) -> ConfigFlowResult:
        errors = {}
        if user_input:
            data, status, error = await self._check({**entry.data, **user_input})
            if not error:
                # Reinstalling the app makes a new identity, which the password vouches for.
                found = status["device_id"]
                others = {e.unique_id for e in self._async_current_entries() if e is not entry}
                if found in others or (step != "certificate_changed" and found != entry.unique_id):
                    return self.async_abort(reason="another_camera")
                return self.async_update_reload_and_abort(entry, data=data)
            errors["base"] = error
        shown = {k: v for k, v in (user_input or entry.data).items() if k != CONF_PASSWORD}
        return self.async_show_form(
            step_id=step,
            data_schema=self.add_suggested_values_to_schema(schema, shown),
            errors=errors,
            description_placeholders={"name": entry.title},
        )
