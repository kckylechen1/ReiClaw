import { useState, useEffect, useCallback } from 'react';
import { Smartphone, Trash2 } from 'lucide-react';
import { getAdminPairCode } from '@/lib/api';
import { basePath } from '@/lib/basePath';
import { OwnerKeyRequiredError, ownerFetch } from '@/lib/ownerKey';
import { Button, Card, ConfirmDialog, ErrorState, PageHeader } from '@/components/ui';
import { t } from '@/lib/i18n';

interface Device {
  id: string;
  name: string | null;
  device_type: string | null;
  paired_at: string;
  last_seen: string;
  ip_address: string | null;
}

export default function Pairing() {
  const [devices, setDevices] = useState<Device[]>([]);
  const [currentId, setCurrentId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [hasLoaded, setHasLoaded] = useState(false);
  const [pairingCode, setPairingCode] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  // The device queued for revocation; non-null opens the confirm dialog.
  const [pendingRevoke, setPendingRevoke] = useState<Device | null>(null);
  // True when /api/devices returned 401/403 — this browser isn't paired, so
  // the list can't be read (distinct from an empty registry).
  const [unauthorized, setUnauthorized] = useState(false);

  const token = localStorage.getItem('reiclaw_token') || '';

  const fetchDevices = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const res = await fetch(`${basePath}/api/devices`, {
        cache: 'no-store',
        headers: { Authorization: `Bearer ${token}` },
      });
      if (res.ok) {
        const data = await res.json();
        const rows: Device[] = data.devices || [];
        setDevices(rows.sort((a, b) => Number(b.id === data.current_device_id) - Number(a.id === data.current_device_id)));
        setCurrentId(data.current_device_id ?? null);
        setUnauthorized(false);
        setHasLoaded(true);
        setLoadError(null);
      } else if (res.status === 401 || res.status === 403) {
        // require_pairing is on and this browser isn't paired (no/invalid
        // token), so the gateway rejects the listing. Distinguish this from a
        // genuinely empty registry — otherwise it reads as "0 paired devices"
        // when really we just can't see them.
        setUnauthorized(true);
        setDevices([]);
        setHasLoaded(true);
        setLoadError(null);
      } else {
        setLoadError(t('pairing.load_error'));
      }
    } catch {
      setLoadError(t('pairing.load_error'));
    } finally {
      setLoading(false);
    }
  }, [token]);

  // Fetch the current pairing code on mount (if one is active)
  useEffect(() => {
    getAdminPairCode()
      .then((data) => {
        if (data.pairing_code) {
          setPairingCode(data.pairing_code);
        }
      })
      .catch(() => {
        // Admin endpoint not reachable — code will show after clicking "Pair New Device"
      });
  }, []);

  useEffect(() => { fetchDevices(); }, [fetchDevices]);

  const handleInitiatePairing = async () => {
    setActionError(null);
    try {
      const res = await ownerFetch(`${basePath}/api/pairing/initiate`, {
        method: 'POST',
        headers: { Authorization: `Bearer ${token}` },
      });
      if (res.ok) {
        const data = await res.json();
        setPairingCode(data.pairing_code);
      } else {
        setActionError(t('pairing.generate_error'));
      }
    } catch (err) {
      setActionError(err instanceof OwnerKeyRequiredError ? err.message : t('pairing.generate_error'));
    }
  };

  const handleRevokeDevice = async (deviceId: string) => {
    setActionError(null);
    try {
      const res = await ownerFetch(`${basePath}/api/devices/${deviceId}`, {
        method: 'DELETE',
        headers: { Authorization: `Bearer ${token}` },
      });
      if (res.ok) {
        setDevices(devices.filter(d => d.id !== deviceId));
      } else {
        setActionError(t('pairing.revoke_error'));
      }
    } catch (err) {
      setActionError(err instanceof OwnerKeyRequiredError ? err.message : t('pairing.revoke_error'));
    } finally {
      setPendingRevoke(null);
    }
  };

  if (loading && !hasLoaded) {
    return (
      <div className="flex items-center justify-center h-64">
        <div className="h-8 w-8 border-2 rounded-full animate-spin border-pc-border border-t-pc-accent" />
      </div>
    );
  }

  return (
    <div className="p-4 md:p-6 space-y-6">
      <PageHeader
        title={t('pairing.title')}
        actions={
          <Button onClick={handleInitiatePairing}>
            <Smartphone className="h-4 w-4" />
            {t('pairing.pair_new_device')}
          </Button>
        }
      />

      {actionError && (
        <ErrorState
          variant="banner"
          message={actionError}
          onDismiss={() => setActionError(null)}
          dismissLabel={t('pairing.dismiss')}
        />
      )}

      {loadError && hasLoaded && (
        <ErrorState
          variant="banner"
          message={loadError}
          onRetry={fetchDevices}
          retrying={loading}
          onDismiss={() => setLoadError(null)}
          dismissLabel={t('pairing.dismiss')}
        />
      )}

      {pairingCode && (
        <Card className="p-6 text-center">
          <p className="text-xs uppercase tracking-wider mb-2 text-pc-text-muted">
            {t('pairing.pairing_code')}
          </p>
          <div className="text-4xl font-mono font-bold tracking-[0.4em] py-4 text-pc-text">
            {pairingCode}
          </div>
          <p className="text-xs text-pc-text-muted">{t('pairing.code_hint')}</p>
        </Card>
      )}

      <Card padded={false} className="overflow-hidden">
        <div className="px-5 py-4 border-b border-pc-border">
          <h3 className="text-sm font-semibold text-pc-text">
            {t('pairing.paired_devices')}
            {unauthorized || (loadError && !hasLoaded) ? '' : ` (${devices.length})`}
          </h3>
        </div>
        {unauthorized ? (
          <div className="p-8 text-center text-sm text-pc-text-muted">
            <p className="font-medium text-pc-text-secondary">
              {t('pairing.unpaired_title')}
            </p>
            <p className="mt-1">
              {t('pairing.unpaired_hint')}
            </p>
          </div>
        ) : loadError && !hasLoaded ? (
          <div className="p-6">
            <ErrorState
              variant="panel"
              message={loadError}
              onRetry={fetchDevices}
              retrying={loading}
            />
          </div>
        ) : devices.length === 0 ? (
          <div className="p-8 text-center text-sm text-pc-text-muted">
            {t('pairing.no_devices')}
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="block md:table w-full text-sm">
              <thead className="hidden md:table-header-group">
                <tr className="border-b border-pc-border text-left text-xs uppercase tracking-wider text-pc-text-muted">
                  <th className="px-5 py-3 font-medium">{t('pairing.name')}</th>
                  <th className="px-5 py-3 font-medium">{t('pairing.type')}</th>
                  <th className="px-5 py-3 font-medium">{t('pairing.paired')}</th>
                  <th className="px-5 py-3 font-medium">{t('pairing.last_seen')}</th>
                  <th className="px-5 py-3 font-medium">{t('pairing.ip')}</th>
                  <th className="px-5 py-3 font-medium text-right">
                    {t('pairing.actions')}
                  </th>
                </tr>
              </thead>
              <tbody className="block md:table-row-group divide-y divide-pc-border">
                {devices.map((device) => (
                  <tr
                    key={device.id}
                    className="grid grid-cols-[1fr_auto] gap-x-2 gap-y-1 px-3 py-4 md:table-row transition-colors hover:bg-pc-elevated/50"
                  >
                    <td className="col-span-2 min-w-0 md:px-5 md:py-3 text-pc-text">
                      {device.id === currentId && (
                        <span className="inline-block mr-2 rounded bg-pc-accent/10 px-2 py-1 text-xs text-pc-accent">This device</span>
                      )}
                      <span className="break-words">{device.name || t('pairing.unnamed')}</span>
                      <code className="block mt-1 text-xs text-pc-text-secondary select-all break-all md:whitespace-nowrap">{device.id}</code>
                    </td>
                    <td className="md:px-5 md:py-3 text-pc-text-secondary">
                      {device.device_type || t('pairing.unknown')}
                    </td>
                    <td className="col-start-1 md:px-5 md:py-3 text-xs text-pc-text-muted">
                      <span className="md:hidden">{t('pairing.paired')} </span>
                      {new Date(device.paired_at).toLocaleDateString()}
                    </td>
                    <td className="col-start-1 md:px-5 md:py-3 text-xs text-pc-text-muted">
                      <span className="md:hidden">{t('pairing.last_seen')} </span>
                      {new Date(device.last_seen).toLocaleString()}
                    </td>
                    <td className="col-start-1 md:px-5 md:py-3 font-mono text-xs break-all text-pc-text-secondary">
                      {device.ip_address || '-'}
                    </td>
                    <td className="col-start-2 row-start-2 row-span-4 self-center md:px-5 md:py-3 text-right">
                      <Button
                        variant="danger"
                        size="sm"
                        className="min-h-11 min-w-11"
                        onClick={() => setPendingRevoke(device)}
                        aria-label={`${t('pairing.revoke')} ${device.name || ''} ${device.id}`}
                      >
                        <Trash2 className="h-4 w-4" />
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      <ConfirmDialog
        open={pendingRevoke !== null}
        danger
        title={t('pairing.revoke_title')}
        message={
          <>
            {t('pairing.revoke_message_prefix')}{' '}
            <span className="text-pc-text-secondary">
              {pendingRevoke?.name || t('pairing.this_device')}
            </span>
            {t('pairing.revoke_message_suffix')}
            <code className="block mt-2 break-all text-xs">{pendingRevoke?.id}</code>
          </>
        }
        confirmLabel={t('pairing.revoke')}
        onConfirm={() => {
          if (pendingRevoke) void handleRevokeDevice(pendingRevoke.id);
        }}
        onClose={() => setPendingRevoke(null)}
      />
    </div>
  );
}
