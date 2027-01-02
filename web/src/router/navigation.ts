import { Inbox, MessageSquare, Radar, Smartphone } from 'lucide-react';

export const navigation = [
  { to: '/agent', icon: MessageSquare, labelKey: 'nav.chat' },
  { to: '/review', icon: Inbox, labelKey: 'nav.review' },
  { to: '/monitor', icon: Radar, labelKey: 'nav.monitor' },
  { to: '/pairing', icon: Smartphone, labelKey: 'nav.pairing' },
];
